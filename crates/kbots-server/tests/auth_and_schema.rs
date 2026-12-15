use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use kbots_core::SecretCipher;
use kbots_server::{AppState, build_router};
use serde_json::{Value, json};
use tower::ServiceExt;

async fn test_app(dev_no_auth: bool) -> (axum::Router, Arc<AppState>, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let db =
        kbots_db::connect_and_migrate(&kbots_db::DbConfig::from_path(dir.path().join("test.db")))
            .await
            .unwrap();
    let state = Arc::new(AppState::new(
        db,
        SecretCipher::generate(),
        dev_no_auth,
        true,
        None,
    ));
    (build_router(state.clone()), state, dir)
}

fn extract_session_cookie(resp: &axum::response::Response) -> String {
    let raw = resp
        .headers()
        .get(header::SET_COOKIE)
        .expect("Set-Cookie header expected")
        .to_str()
        .unwrap();
    raw.split(';').next().unwrap().to_string()
}

#[tokio::test]
async fn concurrent_setup_race_creates_exactly_one_owner() {
    let (app, _state, _dir) = test_app(false).await;

    let mut handles = Vec::new();
    for i in 0..8 {
        let app_clone = app.clone();
        handles.push(tokio::spawn(async move {
            let req = Request::builder()
                .method("POST")
                .uri("/api/auth/setup")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "workspace_name": "Acme",
                        "email": format!("owner{i}@acme.test"),
                        "display_name": format!("Owner {i}"),
                        "password": "super-strong-password"
                    })
                    .to_string(),
                ))
                .unwrap();
            app_clone.oneshot(req).await.unwrap().status()
        }));
    }

    let mut created = 0;
    let mut conflicts = 0;
    for h in handles {
        match h.await.unwrap() {
            StatusCode::CREATED => created += 1,
            StatusCode::CONFLICT => conflicts += 1,
            other => panic!("unexpected status in setup race: {other}"),
        }
    }
    assert_eq!(created, 1, "exactly one caller must win setup");
    assert_eq!(conflicts, 7, "all losing callers must receive 409 Conflict");
}

#[tokio::test]
async fn full_local_auth_member_onboarding_tokens_and_rbac() {
    let (app, _state, _dir) = test_app(false).await;

    // Unauthenticated call to protected route returns 401
    let unauth = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/auth/tokens")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

    // 1. Owner Setup
    let setup_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/auth/setup")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "workspace_name": "Kbots Team",
                        "email": "owner@kbots.test",
                        "display_name": "Alice Owner",
                        "password": "owner-password-123"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(setup_resp.status(), StatusCode::CREATED);
    let owner_cookie = extract_session_cookie(&setup_resp);

    // 2. Owner creates a member account (receiving generated initial_password once)
    let create_member = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/workspace/users")
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::COOKIE, &owner_cookie)
                .body(Body::from(
                    json!({
                        "email": "bob@kbots.test",
                        "display_name": "Bob Member",
                        "role": "member"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(create_member.status(), StatusCode::CREATED);
    let member_body: Value = serde_json::from_slice(
        &axum::body::to_bytes(create_member.into_body(), 1024 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    let initial_pw = member_body["initial_password"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(initial_pw.len() >= 12);

    // 3. Member logs in with initial password
    let login_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/auth/login")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "email": "bob@kbots.test",
                        "password": initial_pw
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(login_resp.status(), StatusCode::OK);
    let member_cookie = extract_session_cookie(&login_resp);

    // 4. Member cannot access owner-only /api/workspace/users -> 403 Forbidden
    let forbidden_get = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/workspace/users")
                .header(header::COOKIE, &member_cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(forbidden_get.status(), StatusCode::FORBIDDEN);

    let forbidden_post = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/workspace/users")
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::COOKIE, &member_cookie)
                .body(Body::from(
                    json!({
                        "email": "eve@kbots.test",
                        "display_name": "Eve"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(forbidden_post.status(), StatusCode::FORBIDDEN);

    // 5. Member changes initial password
    let change_pw = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/auth/change-password")
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::COOKIE, &member_cookie)
                .body(Body::from(
                    json!({
                        "current_password": initial_pw,
                        "new_password": "new-member-password-999"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(change_pw.status(), StatusCode::NO_CONTENT);

    // Old password rejected, new password accepted
    let old_login = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/auth/login")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({ "email": "bob@kbots.test", "password": initial_pw }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(old_login.status(), StatusCode::UNAUTHORIZED);

    let new_login = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/auth/login")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "email": "bob@kbots.test",
                        "password": "new-member-password-999"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(new_login.status(), StatusCode::OK);

    // 6. Personal Access Token (Bearer kb_...) works for auth
    let tok_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/auth/tokens")
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::COOKIE, &member_cookie)
                .body(Body::from(json!({ "name": "cli-token" }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(tok_resp.status(), StatusCode::CREATED);
    let tok_body: Value = serde_json::from_slice(
        &axum::body::to_bytes(tok_resp.into_body(), 1024 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    let bearer = tok_body["plaintext_token"].as_str().unwrap();
    assert!(bearer.starts_with("kb_"));

    let status_with_bearer = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/auth/status")
                .header(header::AUTHORIZATION, format!("Bearer {bearer}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(status_with_bearer.status(), StatusCode::OK);
    let status_json: Value = serde_json::from_slice(
        &axum::body::to_bytes(status_with_bearer.into_body(), 1024 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(status_json["authenticated"], true);
    assert_eq!(status_json["user"]["email"], "bob@kbots.test");

    // 7. Logout invalidates session cookie
    let logout_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/auth/logout")
                .header(header::COOKIE, &member_cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(logout_resp.status(), StatusCode::NO_CONTENT);

    let after_logout = app
        .oneshot(
            Request::builder()
                .uri("/api/auth/tokens")
                .header(header::COOKIE, &member_cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(after_logout.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn onboarding_requires_first_llm_provider_for_owner_until_configured() {
    let (app, _state, _dir) = test_app(false).await;

    // 1. Fresh DB: both needs_setup and needs_llm_setup are true
    let initial_status: Value = serde_json::from_slice(
        &axum::body::to_bytes(
            app.clone()
                .oneshot(
                    Request::builder()
                        .uri("/api/auth/status")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap()
                .into_body(),
            1024 * 1024,
        )
        .await
        .unwrap(),
    )
    .unwrap();
    assert_eq!(initial_status["needs_setup"], true);
    assert_eq!(initial_status["needs_llm_setup"], true);
    assert_eq!(initial_status["authenticated"], false);

    // 2. After owner setup: needs_setup flips false, needs_llm_setup stays true
    let setup_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/auth/setup")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "workspace_name": "Onboarding Workspace",
                        "email": "admin@kbots.test",
                        "display_name": "Admin",
                        "password": "owner-password-123"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(setup_resp.status(), StatusCode::CREATED);
    let owner_cookie = extract_session_cookie(&setup_resp);

    let owner_status_before: Value = serde_json::from_slice(
        &axum::body::to_bytes(
            app.clone()
                .oneshot(
                    Request::builder()
                        .uri("/api/auth/status")
                        .header(header::COOKIE, &owner_cookie)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap()
                .into_body(),
            1024 * 1024,
        )
        .await
        .unwrap(),
    )
    .unwrap();
    assert_eq!(owner_status_before["needs_setup"], false);
    assert_eq!(owner_status_before["needs_llm_setup"], true);
    assert_eq!(owner_status_before["authenticated"], true);

    // 3. Disabled provider does NOT satisfy first LLM onboarding
    let create_disabled = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/providers")
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::COOKIE, &owner_cookie)
                .body(Body::from(
                    json!({
                        "kind": "openai_compatible",
                        "name": "Disabled Provider",
                        "base_url": "https://api.openai.com/v1",
                        "default_model": "gpt-4o-mini",
                        "enabled": false
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(create_disabled.status(), StatusCode::CREATED);
    let disabled_prov: Value = serde_json::from_slice(
        &axum::body::to_bytes(create_disabled.into_body(), 1024 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    let prov_id = disabled_prov["id"].as_str().unwrap();

    let status_with_disabled: Value = serde_json::from_slice(
        &axum::body::to_bytes(
            app.clone()
                .oneshot(
                    Request::builder()
                        .uri("/api/auth/status")
                        .header(header::COOKIE, &owner_cookie)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap()
                .into_body(),
            1024 * 1024,
        )
        .await
        .unwrap(),
    )
    .unwrap();
    assert_eq!(status_with_disabled["needs_llm_setup"], true);

    // 4. Enabling the provider alone does NOT complete onboarding until a thread title model is selected
    let enable_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri(format!("/api/providers/{prov_id}"))
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::COOKIE, &owner_cookie)
                .body(Body::from(json!({ "enabled": true }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(enable_resp.status(), StatusCode::OK);

    let owner_status_without_title_model: Value = serde_json::from_slice(
        &axum::body::to_bytes(
            app.clone()
                .oneshot(
                    Request::builder()
                        .uri("/api/auth/status")
                        .header(header::COOKIE, &owner_cookie)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap()
                .into_body(),
            1024 * 1024,
        )
        .await
        .unwrap(),
    )
    .unwrap();
    assert_eq!(owner_status_without_title_model["needs_setup"], false);
    assert_eq!(owner_status_without_title_model["needs_llm_setup"], true);
    assert_eq!(owner_status_without_title_model["authenticated"], true);

    // 5. Workspace settings validation rejects empty model and unknown provider
    let empty_model_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri("/api/workspace/settings")
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::COOKIE, &owner_cookie)
                .body(Body::from(
                    json!({
                        "thread_title_provider_id": prov_id,
                        "thread_title_model": "   "
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(empty_model_resp.status(), StatusCode::BAD_REQUEST);

    let missing_prov_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri("/api/workspace/settings")
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::COOKIE, &owner_cookie)
                .body(Body::from(
                    json!({
                        "thread_title_provider_id": "nonexistent-provider",
                        "thread_title_model": "gpt-4o-mini"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(missing_prov_resp.status(), StatusCode::BAD_REQUEST);

    // 6. Selecting a thread title model completes onboarding (needs_llm_setup == false)
    let set_title_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri("/api/workspace/settings")
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::COOKIE, &owner_cookie)
                .body(Body::from(
                    json!({
                        "thread_title_provider_id": prov_id,
                        "thread_title_model": "gpt-4o-mini"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(set_title_resp.status(), StatusCode::OK);
    let set_title_body: Value = serde_json::from_slice(
        &axum::body::to_bytes(set_title_resp.into_body(), 1024 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(set_title_body["thread_title_provider_id"], prov_id);
    assert_eq!(set_title_body["thread_title_model"], "gpt-4o-mini");

    let owner_status_after: Value = serde_json::from_slice(
        &axum::body::to_bytes(
            app.clone()
                .oneshot(
                    Request::builder()
                        .uri("/api/auth/status")
                        .header(header::COOKIE, &owner_cookie)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap()
                .into_body(),
            1024 * 1024,
        )
        .await
        .unwrap(),
    )
    .unwrap();
    assert_eq!(owner_status_after["needs_setup"], false);
    assert_eq!(owner_status_after["needs_llm_setup"], false);
    assert_eq!(owner_status_after["authenticated"], true);
    assert_eq!(
        owner_status_after["workspace"]["thread_title_provider_id"],
        prov_id
    );
    assert_eq!(
        owner_status_after["workspace"]["thread_title_model"],
        "gpt-4o-mini"
    );

    // 7. RBAC: workspace member can read settings (200) but cannot update them (403)
    let create_member_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/workspace/users")
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::COOKIE, &owner_cookie)
                .body(Body::from(
                    json!({
                        "email": "member@kbots.test",
                        "display_name": "Member",
                        "role": "member"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(create_member_resp.status(), StatusCode::CREATED);
    let member_created: Value = serde_json::from_slice(
        &axum::body::to_bytes(create_member_resp.into_body(), 1024 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    let member_pw = member_created["initial_password"].as_str().unwrap();

    let member_login = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/auth/login")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "email": "member@kbots.test",
                        "password": member_pw
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(member_login.status(), StatusCode::OK);
    let member_cookie = extract_session_cookie(&member_login);

    let member_get_settings = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/workspace/settings")
                .header(header::COOKIE, &member_cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(member_get_settings.status(), StatusCode::OK);

    let member_put_settings = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri("/api/workspace/settings")
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::COOKIE, &member_cookie)
                .body(Body::from(
                    json!({
                        "thread_title_provider_id": prov_id,
                        "thread_title_model": "gpt-4o"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(member_put_settings.status(), StatusCode::FORBIDDEN);

    // 8. Deleting the configured provider clears workspace thread title settings and re-enables needs_llm_setup
    let del_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("DELETE")
                .uri(format!("/api/providers/{prov_id}"))
                .header(header::COOKIE, &owner_cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(del_resp.status(), StatusCode::NO_CONTENT);

    let owner_status_after_delete: Value = serde_json::from_slice(
        &axum::body::to_bytes(
            app.oneshot(
                Request::builder()
                    .uri("/api/auth/status")
                    .header(header::COOKIE, &owner_cookie)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap()
            .into_body(),
            1024 * 1024,
        )
        .await
        .unwrap(),
    )
    .unwrap();
    assert_eq!(owner_status_after_delete["needs_llm_setup"], true);
    assert!(owner_status_after_delete["workspace"]["thread_title_provider_id"].is_null());
    assert!(owner_status_after_delete["workspace"]["thread_title_model"].is_null());

    // 9. dev_no_auth mode bypasses both needs_setup and needs_llm_setup
    let (dev_app, _dev_state, _dev_dir) = test_app(true).await;
    let dev_status: Value = serde_json::from_slice(
        &axum::body::to_bytes(
            dev_app
                .oneshot(
                    Request::builder()
                        .uri("/api/auth/status")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap()
                .into_body(),
            1024 * 1024,
        )
        .await
        .unwrap(),
    )
    .unwrap();
    assert_eq!(dev_status["needs_setup"], false);
    assert_eq!(dev_status["needs_llm_setup"], false);
    assert_eq!(dev_status["authenticated"], true);
}
