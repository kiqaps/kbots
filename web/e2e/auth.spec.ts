import fs from "node:fs";
import {
  assertNoHorizontalOverflow,
  captureVerificationScreenshot,
  expect,
  test,
} from "./fixtures";

test("auth lifecycle: owner setup, member creation, login, RBAC enforcement & password change", async ({
  page,
  request,
}, testInfo) => {
  const isMobile = testInfo.project.name.includes("mobile");

  // 1. Health & unauthenticated API guard
  const health = await request.get("/api/health");
  expect(health.status()).toBe(200);
  const body = await health.json();
  expect(body.status).toBe("ok");
  expect(body.emulator_mode).toBe(true);
  expect(body.dev_no_auth).toBe(false);

  const unauthBots = await request.get("/api/bots");
  expect(unauthBots.status()).toBe(401);

  // 2. Auto-redirect to /setup on empty DB
  await page.goto("/");
  await expect(page).toHaveURL(/\/setup$/);
  await expect(page.getByTestId("setup-form")).toBeVisible();
  await assertNoHorizontalOverflow(page);

  const setupShot = await captureVerificationScreenshot(page, testInfo, "auth-setup");
  expect(fs.statSync(setupShot).size).toBeGreaterThan(1000);

  // 3. Complete Step 1 (Owner Setup) -> stays on /setup for enforced Step 2 (First LLM)
  await page.fill("#setup-ws", "Acme Ops");
  await page.fill("#setup-name", "Ada Owner");
  await page.fill("#setup-email", "owner@acme.local");
  await page.fill("#setup-pw", "OwnerPass123!");
  await page.getByTestId("setup-form").locator('button[type="submit"]').click();

  await expect(page).toHaveURL(/\/setup$/);
  await expect(page.getByTestId("onboarding-llm-step")).toBeVisible();
  await assertNoHorizontalOverflow(page);

  // Attempting to bypass Step 2 by navigating directly to "/" redirects back to /setup
  await page.goto("/");
  await expect(page).toHaveURL(/\/setup$/);
  await expect(page.getByTestId("onboarding-llm-step")).toBeVisible();

  // Mock model discovery endpoint to verify OpenAI-compatible discovery + dropdown selection
  await page.route("**/api/providers/discover-models", async (route) => {
    const body = route.request().postDataJSON() as { provider_id?: string };
    if (body?.provider_id) {
      await route.fulfill({
        status: 200,
        contentType: "application/json",
        body: JSON.stringify({
          ok: true,
          models: ["gpt-5.4", "gpt-5.4-mini", "gpt-5.3-codex"],
          message: "Connected to OpenAI ChatGPT subscription (3 models available)",
        }),
      });
      return;
    }
    await route.fulfill({
      status: 200,
      contentType: "application/json",
      body: JSON.stringify({
        ok: true,
        models: ["gpt-4o", "gpt-4o-mini", "o3-mini"],
        message: "Connected to https://api.openai.com/v1 (3 models available)",
      }),
    });
  });

  // Verify OAuth tab renders Device Code sign-in option cleanly, then switch back to OpenAI-Compatible
  await page.getByTestId("onboarding-tab-oauth").click();
  await expect(page.getByTestId("onboarding-oauth-start-btn")).toBeVisible();
  await assertNoHorizontalOverflow(page);
  await page.getByTestId("onboarding-tab-compatible").click();

  // Fill OpenAI-compatible provider details, run model discovery, pick from combobox & complete onboarding
  await page.getByTestId("onboarding-provider-name").fill("Acme OpenAI");
  await page.getByTestId("onboarding-base-url").fill("https://api.openai.com/v1");
  await page.getByTestId("onboarding-api-key").fill("sk-e2e-test-key");
  await page.getByTestId("discover-models-btn").click();

  const modelCombobox = page.getByTestId("onboarding-model-combobox");
  await expect(modelCombobox).toBeVisible();
  await expect(page.getByTestId("model-discovery-status")).toContainText("3 models available");
  await expect(page.getByTestId("onboarding-model-combobox-count")).toContainText("3 models");
  await expect(modelCombobox).toHaveValue("gpt-4o");

  // Opening combobox with pre-selected value still shows all discovered models, and typing filters live
  await page.getByTestId("onboarding-model-combobox-trigger").click();
  await expect(page.getByTestId("onboarding-model-combobox-listbox")).toBeVisible();
  await expect(page.getByTestId("onboarding-model-combobox-option-gpt-4o")).toBeVisible();
  await expect(page.getByTestId("onboarding-model-combobox-option-o3-mini")).toBeVisible();
  await modelCombobox.fill("o3");
  await expect(page.getByTestId("onboarding-model-combobox-option-o3-mini")).toBeVisible();
  await expect(page.getByTestId("onboarding-model-combobox-option-gpt-4o")).toHaveCount(0);
  await page.getByTestId("onboarding-model-combobox-option-o3-mini").click();
  await expect(modelCombobox).toHaveValue("o3-mini");

  await page.getByTestId("onboarding-model-combobox-trigger").click();
  await page.getByTestId("onboarding-model-combobox-option-gpt-4o").click();
  await expect(modelCombobox).toHaveValue("gpt-4o");

  // Thread Title Generation model is required: submitting without selecting one stays on /setup with an alert
  const titleModelCombobox = page.getByTestId("onboarding-title-model-combobox");
  await expect(titleModelCombobox).toBeVisible();
  await expect(titleModelCombobox).toHaveValue("");
  await expect(page.getByTestId("onboarding-title-model-combobox-count")).toContainText("3 models");
  await page.getByTestId("onboarding-complete-btn").click();
  await expect(page).toHaveURL(/\/setup$/);
  await expect(page.getByTestId("onboarding-form-error")).toContainText(
    "Select at least one model to generate thread titles",
  );

  // Filter and select a dedicated model for generating thread titles via combobox and complete onboarding
  await titleModelCombobox.fill("4o-mini");
  await expect(page.getByTestId("onboarding-title-model-combobox-listbox")).toBeVisible();
  await expect(page.getByTestId("onboarding-title-model-combobox-option-gpt-4o-mini")).toBeVisible();
  await expect(page.getByTestId("onboarding-title-model-combobox-option-gpt-4o")).toHaveCount(0);
  await page.getByTestId("onboarding-title-model-combobox-option-gpt-4o-mini").click();
  await expect(titleModelCombobox).toHaveValue("gpt-4o-mini");
  await assertNoHorizontalOverflow(page);

  const llmSetupShot = await captureVerificationScreenshot(page, testInfo, "auth-onboarding-llm");
  expect(fs.statSync(llmSetupShot).size).toBeGreaterThan(1000);

  await page.getByTestId("onboarding-complete-btn").click();

  await expect(page).toHaveURL(/\/$/);
  await expect(page.getByTestId("theme-toggle-btn")).toBeVisible();
  await assertNoHorizontalOverflow(page);

  // 4. Owner navigates to System Settings -> verifies saved LLM provider & thread title model, tests OAuth model discovery dropdown & creates member
  if (isMobile) {
    await page.getByTestId("mobile-tab-settings").click();
    await page.getByTestId("mobile-settings-system").click();
  } else {
    await page.getByTestId("nav-system").click();
  }

  await page.getByTestId("system-settings-tab-providers").click();
  await expect(page.getByTestId("llm-providers-section")).toBeVisible();
  await expect(page.getByTestId("llm-providers-list")).toContainText("Acme OpenAI");
  await expect(page.getByTestId("llm-providers-list")).toContainText("gpt-4o");

  // Verify Thread Title Generation settings card displays the onboarding selection and allows updating it
  await expect(page.getByTestId("thread-title-settings-card")).toBeVisible();
  await expect(page.getByTestId("thread-title-current-config")).toContainText("Acme OpenAI");
  await expect(page.getByTestId("thread-title-current-config")).toContainText("gpt-4o-mini");
  await page.getByTestId("thread-title-discover-btn").click();
  const settingsTitleModelCombobox = page.getByTestId("thread-title-model-combobox");
  await expect(settingsTitleModelCombobox).toBeVisible();
  await expect(page.getByTestId("thread-title-model-combobox-count")).toContainText("3 models");
  await settingsTitleModelCombobox.fill("5.4-mini");
  await expect(page.getByTestId("thread-title-model-combobox-option-gpt-5.4-mini")).toBeVisible();
  await page.getByTestId("thread-title-model-combobox-option-gpt-5.4-mini").click();
  await expect(settingsTitleModelCombobox).toHaveValue("gpt-5.4-mini");
  await page.getByTestId("save-thread-title-model-btn").click();
  await expect(page.getByTestId("thread-title-saved-msg")).toBeVisible();
  await expect(page.getByTestId("thread-title-current-config")).toContainText("gpt-5.4-mini");

  // Verify OpenAI OAuth Device Code flow auto-discovers models and presents dropdown in System Settings
  let oauthUpdatedModel: string | null = null;
  await page.route("**/api/providers/openai-oauth/device/start", async (route) => {
    await route.fulfill({
      status: 200,
      contentType: "application/json",
      body: JSON.stringify({
        session_id: "oauthdev_e2e_1",
        verification_uri: "https://auth.openai.com/codex/device",
        user_code: "ABCD-EFGH",
        interval_secs: 1,
        expires_at: new Date(Date.now() + 600_000).toISOString(),
      }),
    });
  });
  await page.route("**/api/providers/openai-oauth/device/poll", async (route) => {
    await route.fulfill({
      status: 200,
      contentType: "application/json",
      body: JSON.stringify({
        status: "connected",
        provider: {
          id: "prov_oauth_e2e",
          workspace_id: "ws_e2e",
          kind: "openai_oauth",
          name: "OpenAI ChatGPT",
          is_default: false,
          enabled: true,
          base_url: null,
          api_mode: null,
          default_model: "gpt-5.4",
          has_api_key: false,
          has_custom_headers: false,
          custom_header_keys: [],
          oauth_connected: true,
          oauth_account_id: "acct_e2e",
          oauth_email: "owner@acme.local",
          oauth_plan_type: "plus",
          oauth_expires_at: new Date(Date.now() + 86_400_000).toISOString(),
          created_at: new Date().toISOString(),
          updated_at: new Date().toISOString(),
        },
      }),
    });
  });
  await page.route("**/api/providers/prov_oauth_e2e", async (route) => {
    const body = route.request().postDataJSON() as { default_model?: string };
    oauthUpdatedModel = body?.default_model ?? null;
    await route.fulfill({
      status: 200,
      contentType: "application/json",
      body: JSON.stringify({
        id: "prov_oauth_e2e",
        workspace_id: "ws_e2e",
        kind: "openai_oauth",
        name: "OpenAI ChatGPT",
        is_default: false,
        enabled: true,
        base_url: null,
        api_mode: null,
        default_model: oauthUpdatedModel,
        has_api_key: false,
        has_custom_headers: false,
        custom_header_keys: [],
        oauth_connected: true,
        oauth_account_id: "acct_e2e",
        oauth_email: "owner@acme.local",
        oauth_plan_type: "plus",
        oauth_expires_at: new Date(Date.now() + 86_400_000).toISOString(),
        created_at: new Date().toISOString(),
        updated_at: new Date().toISOString(),
      }),
    });
  });

  await page.getByTestId("connect-openai-oauth-btn").click();
  await page.getByTestId("start-device-flow-btn").click();
  await expect(page.getByTestId("oauth-device-connected")).toBeVisible({ timeout: 10_000 });
  const oauthModelCombobox = page.getByTestId("oauth-connected-model-combobox");
  await expect(oauthModelCombobox).toBeVisible();
  await expect(oauthModelCombobox).toHaveValue("gpt-5.4");
  await expect(page.getByTestId("oauth-connected-model-combobox-count")).toContainText("3 models");
  await oauthModelCombobox.fill("codex");
  await expect(page.getByTestId("oauth-connected-model-combobox-option-gpt-5.3-codex")).toBeVisible();
  await expect(page.getByTestId("oauth-connected-model-combobox-option-gpt-5.4")).toHaveCount(0);
  await page.getByTestId("oauth-connected-model-combobox-option-gpt-5.3-codex").click();
  await expect(oauthModelCombobox).toHaveValue("gpt-5.3-codex");
  await page.getByTestId("oauth-connected-done-btn").click();
  await expect(page.getByTestId("oauth-device-dialog")).toHaveCount(0);
  expect(oauthUpdatedModel).toBe("gpt-5.3-codex");

  await page.getByTestId("system-settings-tab-members").click();
  await expect(page.getByTestId("workspace-users-section")).toBeVisible();
  await page
    .getByTestId("workspace-users-section")
    .getByPlaceholder("teammate@example.com")
    .fill("member@acme.local");
  await page
    .getByTestId("workspace-users-section")
    .getByPlaceholder("Display Name")
    .fill("Alex Member");
  await page
    .getByTestId("workspace-users-section")
    .locator('button[type="submit"]')
    .click();

  await expect(page.getByTestId("member-initial-password-banner")).toBeVisible();
  await expect(page.getByTestId("workspace-users-section")).toContainText("member@acme.local");
  const initialPassword = (
    await page.getByTestId("member-initial-password").textContent()
  )?.trim();
  expect(initialPassword && initialPassword.length >= 8).toBe(true);

  // 5. Logout as Owner
  if (isMobile) {
    await page.getByTestId("mobile-menu-btn").click();
    await page.getByTestId("drawer-logout-btn").click();
  } else {
    await page.getByTestId("logout-btn").click();
  }
  await expect(page).toHaveURL(/\/login$/);
  await expect(page.getByTestId("login-form")).toBeVisible();
  await assertNoHorizontalOverflow(page);

  const loginShot = await captureVerificationScreenshot(page, testInfo, "auth-login");
  expect(fs.statSync(loginShot).size).toBeGreaterThan(1000);

  // 6. Login as Member with initial password
  await page.fill("#login-email", "member@acme.local");
  await page.fill("#login-pw", initialPassword!);
  await page.getByTestId("login-form").locator('button[type="submit"]').click();
  await expect(page).toHaveURL(/\/$/);

  // 7. Member navigates to System Settings -> Users section hidden, API returns 403, password change works
  if (isMobile) {
    await page.getByTestId("mobile-tab-settings").click();
    await page.getByTestId("mobile-settings-system").click();
  } else {
    await page.getByTestId("nav-system").click();
  }
  await expect(page.getByTestId("system-settings-tab-providers")).toHaveCount(0);
  await expect(page.getByTestId("system-settings-tab-logs")).toHaveCount(0);
  await expect(page.getByTestId("system-settings-tab-members")).toHaveCount(0);
  await expect(page.getByTestId("workspace-users-section")).toHaveCount(0);
  await page.getByTestId("system-settings-tab-password").click();
  await expect(page.getByTestId("change-password-form")).toBeVisible();

  // Verify API enforces 403 for member on owner-only endpoints (using authenticated page context)
  const usersRes = await page.request.get("/api/workspace/users");
  expect(usersRes.status()).toBe(403);

  const stdioRes = await page.request.post("/api/integrations", {
    data: {
      kind: "mcp_stdio",
      name: "Forbidden Stdio",
      config: { command: "echo", args: [] },
    },
  });
  expect(stdioRes.status()).toBe(403);

  // Change password as member
  await page
    .getByTestId("change-password-form")
    .getByPlaceholder("Current password")
    .fill(initialPassword!);
  await page
    .getByTestId("change-password-form")
    .getByPlaceholder("New password (min 8 chars)")
    .fill("MemberNewPass999!");
  await page.getByTestId("change-password-form").locator('button[type="submit"]').click();
  await expect(page.getByTestId("change-password-success")).toBeVisible();

  await assertNoHorizontalOverflow(page);
  const memberSettingsShot = await captureVerificationScreenshot(
    page,
    testInfo,
    "auth-member-settings",
  );
  expect(fs.statSync(memberSettingsShot).size).toBeGreaterThan(1000);

  // 8. Member opens Integrations -> Add Integration -> mcp_stdio option is hidden
  if (isMobile) {
    await page.getByTestId("mobile-settings-integrations").click();
  } else {
    await page.getByTestId("nav-integrations").click();
  }
  await expect(page.getByTestId("integrations-page")).toBeVisible();
  await page.getByTestId("add-integration-btn").click();
  const kindOptions = await page
    .getByTestId("integration-kind-select")
    .locator("option")
    .evaluateAll((opts) => opts.map((o) => (o as HTMLOptionElement).value));
  expect(kindOptions).not.toContain("mcp_stdio");
  expect(kindOptions).toContain("slack");
  expect(kindOptions).toContain("github");
  expect(kindOptions).toContain("mcp_http");
});
