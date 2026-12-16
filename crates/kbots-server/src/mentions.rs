use std::collections::HashSet;

use kbots_db::{BotRow, UserRow};

const MAX_HANDLE_LEN: usize = 48;

/// Strips fenced code blocks (``` or ~~~) and inline code spans (`...`) before scanning
/// for `@handle` mentions so code snippets do not accidentally trigger bots or notifications.
fn strip_code_spans(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut in_fence: Option<char> = None;
    let mut fence_len: usize = 0;

    for line in input.split_inclusive('\n') {
        let trimmed = line.trim_start();
        if let Some(fch) = in_fence {
            let count = trimmed.chars().take_while(|&c| c == fch).count();
            if count >= fence_len && trimmed[count..].trim().is_empty() {
                in_fence = None;
                fence_len = 0;
            }
            out.push('\n');
            continue;
        }
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            let fch = trimmed.chars().next().unwrap();
            let count = trimmed.chars().take_while(|&c| c == fch).count();
            in_fence = Some(fch);
            fence_len = count;
            out.push('\n');
            continue;
        }

        // Strip inline backtick spans on this line
        let bytes = line.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'`' {
                let tick_start = i;
                while i < bytes.len() && bytes[i] == b'`' {
                    i += 1;
                }
                let ticks = i - tick_start;
                // Find matching closing run of exact length `ticks`
                let mut found_close = None;
                let mut j = i;
                while j < bytes.len() {
                    if bytes[j] == b'`' {
                        let c_start = j;
                        while j < bytes.len() && bytes[j] == b'`' {
                            j += 1;
                        }
                        if j - c_start == ticks {
                            found_close = Some(j);
                            break;
                        }
                    } else {
                        j += 1;
                    }
                }
                if let Some(close_end) = found_close {
                    out.push(' ');
                    i = close_end;
                } else {
                    // Unclosed backticks — keep literally
                    out.push_str(&line[tick_start..i]);
                }
            } else {
                // Advance one UTF-8 char
                let ch = line[i..].chars().next().unwrap();
                out.push(ch);
                i += ch.len_utf8();
            }
        }
    }
    out
}

/// Extracts unique lowercase `@handle` tokens from a message, ignoring fenced and inline code
/// as well as email addresses (`user@example.com`). Preserves first-seen order.
pub fn extract_mentions(content: &str) -> Vec<String> {
    let cleaned = strip_code_spans(content);
    let bytes = cleaned.as_bytes();
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    let mut i = 0;

    while i < bytes.len() {
        if bytes[i] == b'@' {
            let preceded_by_ident = i > 0
                && (bytes[i - 1].is_ascii_alphanumeric()
                    || bytes[i - 1] == b'_'
                    || bytes[i - 1] == b'-');
            if !preceded_by_ident && i + 1 < bytes.len() && bytes[i + 1].is_ascii_alphanumeric() {
                let start = i + 1;
                let mut end = start;
                while end < bytes.len()
                    && end - start < MAX_HANDLE_LEN
                    && (bytes[end].is_ascii_alphanumeric()
                        || bytes[end] == b'-'
                        || bytes[end] == b'_')
                {
                    end += 1;
                }
                // Trim trailing punctuation-like separators
                let raw = cleaned[start..end].trim_end_matches(['-', '_']);
                if !raw.is_empty() {
                    let norm = raw.to_ascii_lowercase();
                    if seen.insert(norm.clone()) {
                        out.push(norm);
                    }
                }
                i = end;
                continue;
            }
        }
        i += 1;
    }

    out
}

#[derive(Debug, Clone)]
pub struct ResolvedMentions {
    pub bots: Vec<BotRow>,
    pub users: Vec<UserRow>,
}

/// Resolves extracted `@handle` tokens against the team's member bots and workspace users.
/// - `@all` expands to all bots in `team_bots` (excluding `exclude_bot_id` if sender is a bot).
/// - Self-mentions of `exclude_bot_id` or `exclude_user_id` are ignored.
pub fn resolve_team_mentions(
    content: &str,
    team_bots: &[BotRow],
    workspace_users: &[UserRow],
    exclude_bot_id: Option<&str>,
    exclude_user_id: Option<&str>,
) -> ResolvedMentions {
    let tokens = extract_mentions(content);
    let mut bots = Vec::new();
    let mut seen_bots = HashSet::new();
    let mut users = Vec::new();
    let mut seen_users = HashSet::new();

    for token in tokens {
        if token == "all" {
            for bot in team_bots {
                if exclude_bot_id == Some(bot.id.as_str()) {
                    continue;
                }
                if seen_bots.insert(bot.id.clone()) {
                    bots.push(bot.clone());
                }
            }
            continue;
        }

        if let Some(bot) = team_bots
            .iter()
            .find(|b| b.slug.eq_ignore_ascii_case(&token))
        {
            if exclude_bot_id != Some(bot.id.as_str()) && seen_bots.insert(bot.id.clone()) {
                bots.push(bot.clone());
            }
            continue;
        }

        if let Some(user) = workspace_users
            .iter()
            .find(|u| u.handle.eq_ignore_ascii_case(&token))
            && exclude_user_id != Some(user.id.as_str())
            && seen_users.insert(user.id.clone())
        {
            users.push(user.clone());
        }
    }

    ResolvedMentions { bots, users }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_mentions_and_ignores_code_and_emails() {
        let text = r#"
Oi @Dev, por favor peça para @Reviewer-1 revisar com @alice!
Ignorar email user@example.com e código inline `@ghost` e:
```
@fenced_bot
```
Também vale @ALL e duplicata @dev.
"#;
        assert_eq!(
            extract_mentions(text),
            vec!["dev", "reviewer-1", "alice", "all"]
        );
    }

    #[test]
    fn excludes_self_and_expands_all() {
        let make_bot = |id: &str, slug: &str| BotRow {
            id: id.to_string(),
            workspace_id: "ws".to_string(),
            name: slug.to_string(),
            slug: slug.to_string(),
            description: String::new(),
            system_prompt: String::new(),
            harness_type: "emulator".to_string(),
            harness_model: None,
            harness_config_json: "{}".to_string(),
            sandbox_provider: "none".to_string(),
            sandbox_config_json: "{}".to_string(),
            manages_environment: 0,
            status: "active".to_string(),
            created_at: String::new(),
            updated_at: String::new(),
        };
        let b1 = make_bot("b1", "writer");
        let b2 = make_bot("b2", "reviewer");
        let u1 = UserRow {
            id: "u1".to_string(),
            workspace_id: "ws".to_string(),
            email: "alice@example.com".to_string(),
            display_name: "Alice".to_string(),
            handle: "alice".to_string(),
            password_hash: String::new(),
            role: "owner".to_string(),
            created_at: String::new(),
            updated_at: String::new(),
        };

        // Bot b1 mentions @all and @alice -> should trigger only b2 and notify u1
        let resolved = resolve_team_mentions(
            "Done! @all please check and @alice review.",
            &[b1.clone(), b2.clone()],
            std::slice::from_ref(&u1),
            Some("b1"),
            None,
        );
        assert_eq!(resolved.bots.len(), 1);
        assert_eq!(resolved.bots[0].id, "b2");
        assert_eq!(resolved.users.len(), 1);
        assert_eq!(resolved.users[0].id, "u1");

        // Self-mention by b1 is ignored
        let self_only = resolve_team_mentions(
            "@writer checking myself",
            &[b1, b2],
            &[u1],
            Some("b1"),
            None,
        );
        assert!(self_only.bots.is_empty());
        assert!(self_only.users.is_empty());
    }
}
