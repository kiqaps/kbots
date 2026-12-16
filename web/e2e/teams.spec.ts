import type { Page } from "@playwright/test";
import { assertNoHorizontalOverflow, expect, test } from "./fixtures";

async function createBot(page: Page, isMobile: boolean, name: string, handle: string) {
  const emptyBtn = page.getByTestId("empty-create-bot-btn");
  if (await emptyBtn.isVisible().catch(() => false)) {
    await emptyBtn.click();
  } else if (isMobile) {
    await page.getByTestId("mobile-menu-btn").click();
    await page.getByTestId("drawer-new-bot-btn").click();
  } else {
    await page.getByTestId("new-bot-btn").click();
  }

  await expect(page.getByTestId("bot-form")).toBeVisible();
  await page.fill("#bot-name", name);
  await page.getByTestId("bot-handle-input").fill(handle);
  await page.fill("#bot-desc", `${name} specialist`);
  await page.fill("#bot-model", "gpt-4o-mini");
  await page.selectOption("#bot-sandbox", "emulator_cua");
  await page.getByTestId("bot-form").locator('button[type="submit"]').click();
  await expect(page.getByTestId("active-bot-name")).toHaveText(name);
}

test("teams: create team, @mentions autocomplete, parallel bots, user notification deep-link, and shared files", async ({
  page,
}, testInfo) => {
  const isMobile = testInfo.project.name.includes("mobile");
  const suffix = isMobile ? "m" : "d";
  const writerHandle = `writer-${suffix}`;
  const reviewerHandle = `reviewer-${suffix}`;
  const teamName = `Editorial ${suffix.toUpperCase()}`;

  await page.goto("/");
  await createBot(page, isMobile, `Writer ${suffix.toUpperCase()}`, writerHandle);
  await createBot(page, isMobile, `Reviewer ${suffix.toUpperCase()}`, reviewerHandle);

  // Create a Team with both bots
  if (isMobile) {
    await page.getByTestId("mobile-menu-btn").click();
    await page.getByTestId("drawer-new-team-btn").click();
  } else {
    await page.getByTestId("new-team-btn").click();
  }

  await expect(page.getByTestId("team-form")).toBeVisible();
  await page.getByTestId("team-name-input").fill(teamName);
  await page.getByTestId("team-desc-input").fill("Writes and reviews drafts together");
  await page.getByTestId("team-prompt-input").fill("Always save drafts in the shared workspace.");

  // Select strictly writerHandle and reviewerHandle (deselect any pre-selected bot from prior runs)
  const botOptions = page.getByTestId("team-bots-picker").locator("button");
  const optionCount = await botOptions.count();
  for (let i = 0; i < optionCount; i++) {
    const opt = botOptions.nth(i);
    const txt = (await opt.textContent()) ?? "";
    const shouldSelect = txt.includes(`@${reviewerHandle}`) || txt.includes(`@${writerHandle}`);
    const isChecked = (await opt.locator("svg").count()) > 0;
    if (shouldSelect !== isChecked) {
      await opt.click();
    }
  }

  await page.getByTestId("team-submit-btn").click();
  await expect(page.getByTestId("active-team-name")).toHaveText(teamName);
  await assertNoHorizontalOverflow(page);

  // 1. Verify @ autocomplete opens and inserts @all
  const input = page.getByTestId("chat-input");
  await input.click();
  await input.type("@al");
  await expect(page.getByTestId("mention-autocomplete")).toBeVisible();
  await page.getByTestId("mention-option-all").click();
  await expect(input).toHaveValue("@all ");

  // 2. Send a message WITHOUT any mention first -> 0 assistant replies
  await input.fill("Background context without any mention.");
  await page.getByTestId("chat-send-btn").click();
  await expect(page.getByTestId("chat-msg-user")).toHaveCount(1, { timeout: 10_000 });
  await page.waitForTimeout(400);
  await expect(page.getByTestId("chat-msg-assistant")).toHaveCount(0);

  // 3. Send @all -> both bots reply in parallel!
  await input.fill("@all hello team!");
  await page.getByTestId("chat-send-btn").click();
  await expect(
    page
      .getByTestId("chat-msg-user")
      .locator('[data-testid="chat-mention"][data-mention-handle="all"][data-mention-kind="all"]'),
  ).toBeVisible({ timeout: 10_000 });
  await expect(page.getByTestId("chat-msg-assistant")).toHaveCount(2, { timeout: 15_000 });
  await expect(
    page.locator(`[data-testid="chat-msg-assistant"][data-bot-handle="${writerHandle}"]`),
  ).toBeVisible({ timeout: 15_000 });
  await expect(
    page.locator(`[data-testid="chat-msg-assistant"][data-bot-handle="${reviewerHandle}"]`),
  ).toBeVisible({ timeout: 15_000 });

  // 4. Bot writes to shared workspace & triggers bot->bot->user notification chain!
  const writePrompt = `@${writerHandle} [call:kbots.team_file_write path="draft.md" content="Shared Draft v1"] [simulate:reply mention="${reviewerHandle}" text="Please review draft.md [simulate:reply mention=\\"dev-owner\\" text=\\"Ready for approval! (skip \`@ghost\` and user@example.com)\\"]"]`;
  await input.fill(writePrompt);
  await page.getByTestId("chat-send-btn").click();

  // Wait for reviewer's reply mentioning @dev-owner
  await expect(page.getByTestId("chat-timeline")).toContainText("Ready for approval!", {
    timeout: 20_000,
  });

  // Verify assistant Markdown messages style @mentions distinctly (and ignore inline code / emails)
  await expect(
    page
      .locator(`[data-testid="chat-msg-assistant"][data-bot-handle="${writerHandle}"]`)
      .locator(
        `[data-testid="chat-mention"][data-mention-handle="${reviewerHandle}"][data-mention-kind="bot"]`,
      ),
  ).toBeVisible();
  await expect(
    page
      .locator(`[data-testid="chat-msg-assistant"][data-bot-handle="${reviewerHandle}"]`)
      .locator(
        '[data-testid="chat-mention"][data-mention-handle="dev-owner"][data-mention-kind="self"]',
      ),
  ).toBeVisible();
  await expect(
    page.locator('[data-testid="chat-mention"][data-mention-handle="ghost"]'),
  ).toHaveCount(0);
  await expect(
    page.locator('[data-testid="chat-mention"][data-mention-handle="example"]'),
  ).toHaveCount(0);

  // 5. Verify notification arrived with direct link to the team thread
  const teamThreadUrl = page.url();
  expect(teamThreadUrl).toContain("/teams/");

  // Navigate away to Settings, then click the notification's "Open thread" link to verify deep-link!
  if (isMobile) {
    await page.getByTestId("mobile-tab-settings").click();
  } else {
    await page.getByTestId("nav-system").click();
  }
  await expect(page).toHaveURL(/\/settings\/system/);

  await page.getByTestId("notifications-trigger").click();
  const notifList = page.getByTestId("notifications-list");
  await expect(notifList).toContainText(`@${reviewerHandle}`, { timeout: 10_000 });
  await notifList.locator('[data-testid^="notification-open-thread-"]').first().click();

  // Deep-link lands straight back on the team thread with the messages visible!
  await expect(page).toHaveURL(/\/teams\/[^/]+\/threads\/[^/]+/);
  await expect(page.getByTestId("active-team-name")).toHaveText(teamName);
  await expect(page.getByTestId("chat-timeline")).toContainText("Ready for approval!", {
    timeout: 10_000,
  });

  // 6. Verify Shared Team Workspace Files tab shows the bot-written file and allows user edits
  if (isMobile) {
    await page.getByTestId("mobile-tab-routines").click();
  } else {
    await page.getByTestId("right-tab-files").click();
  }
  await expect(page.getByTestId("team-files-panel")).toBeVisible();
  await expect(page.getByTestId("team-file-item-draft.md")).toBeVisible({ timeout: 10_000 });
  await page.getByTestId("team-file-item-draft.md").click();
  await expect(page.getByTestId("team-file-editor-textarea")).toHaveValue("Shared Draft v1");
  await page.getByTestId("team-file-editor-textarea").fill("Shared Draft v2 (edited by user)");
  await page.getByTestId("team-file-save-btn").click();
  await assertNoHorizontalOverflow(page);
});
