import fs from "node:fs";
import type { Page } from "@playwright/test";
import {
  assertNoHorizontalOverflow,
  captureVerificationScreenshot,
  expect,
  test,
} from "./fixtures";

async function createBotViaUi(page: Page, isMobile: boolean, name: string) {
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
  await page.fill("#bot-desc", "Automated E2E verification bot");
  await page.selectOption("#bot-harness", "emulator");
  await page.selectOption("#bot-sandbox", "emulator_cua");
  await page.getByTestId("bot-form").locator('button[type="submit"]').click();

  await expect(page.getByTestId("active-bot-name")).toHaveText(name);
}

test("chat: streaming markdown, MCP tool calls, cancel turn, memory & notifications", async ({
  page,
}, testInfo) => {
  const isMobile = testInfo.project.name.includes("mobile");
  const tag = isMobile ? "Mobile" : "Desktop";
  const botName = `ChatBot ${tag}`;

  await page.goto("/");
  await createBotViaUi(page, isMobile, botName);

  // Send prompt that invokes internal MCP tools (memory_write + notify_user)
  const alertTitle = `Deploy Alert ${tag}`;
  const prompt = `Save memory [call:kbots.memory_write key="release_tag" content="kbots-v1-ready"] and notify [call:kbots.notify_user title="${alertTitle}" body="All systems nominal"]`;
  await page.getByTestId("chat-input").fill(prompt);
  await page.getByTestId("chat-send-btn").click();

  // Wait for tool-call cards & assistant reply
  await expect(page.getByTestId("tool-call-card").first()).toBeVisible({ timeout: 20_000 });
  await expect(page.getByTestId("chat-msg-assistant").first()).toBeVisible({ timeout: 20_000 });
  // Expand the first tool call card to verify inspector
  await page.getByTestId("tool-call-card").first().locator("button").first().click();

  await assertNoHorizontalOverflow(page);
  const chatShot = await captureVerificationScreenshot(page, testInfo, "chat-streaming");
  expect(fs.statSync(chatShot).size).toBeGreaterThan(1000);

  // Test Stop / Cancel on slow turn
  await page.getByTestId("chat-input").fill("Run slow task [simulate:slow ms=10000]");
  await page.getByTestId("chat-send-btn").click();
  await expect(page.getByTestId("chat-stop-btn")).toBeVisible({ timeout: 10_000 });
  await page.getByTestId("chat-stop-btn").click();
  await expect(page.getByTestId("msg-cancelled-badge")).toBeVisible({ timeout: 15_000 });

  // Verify Memory panel shows bot-saved memory + UI memory creation
  if (isMobile) {
    await page.getByTestId("mobile-tab-routines").click();
    await page.getByTestId("mobile-subtab-memory").click();
  } else {
    await page.getByTestId("right-tab-memory").click();
  }
  await expect(page.getByTestId("memory-list")).toContainText("release_tag", {
    timeout: 10_000,
  });
  await expect(page.getByTestId("memory-list")).toContainText("kbots-v1-ready");

  // Search memory
  await page.getByTestId("memory-search-input").fill("kbots-v1-ready");
  await expect(page.getByTestId("memory-list")).toContainText("release_tag");
  await page.getByTestId("memory-search-input").fill("");

  // Verify Notifications popover received notify_user
  await page.getByTestId("notifications-trigger").click();
  await expect(page.getByText(alertTitle, { exact: true }).first()).toBeVisible({
    timeout: 10_000,
  });
  await assertNoHorizontalOverflow(page);
});

test("computer: live screen update via agent tool, PTY terminal & file explorer CRUD", async ({
  page,
}, testInfo) => {
  const isMobile = testInfo.project.name.includes("mobile");
  const tag = isMobile ? "Mobile" : "Desktop";
  const botName = `ComputerBot ${tag}`;

  await page.goto("/");
  await createBotViaUi(page, isMobile, botName);

  // Navigate agent browser via chat so sandbox auto-starts and renders https://kbots.dev
  await page
    .getByTestId("chat-input")
    .fill('Open site [call:cua.browser_navigate url="https://kbots.dev"]');
  await page.getByTestId("chat-send-btn").click();
  await expect(page.getByTestId("tool-call-card").first()).toBeVisible({ timeout: 20_000 });
  await expect(page.getByTestId("chat-stop-btn")).toHaveCount(0, { timeout: 20_000 });

  // Open Computer panel -> Screen tab
  if (isMobile) {
    await page.getByTestId("mobile-tab-computer").click();
  } else {
    await page.getByTestId("right-tab-computer").click();
  }
  await expect(page.getByTestId("sandbox-state-badge")).toContainText("running", {
    timeout: 15_000,
  });
  await expect(page.getByTestId("computer-screen-img")).toBeVisible({ timeout: 15_000 });
  const initialSrc = await page.getByTestId("computer-screen-img").getAttribute("src");
  expect(initialSrc?.startsWith("blob:")).toBe(true);

  await assertNoHorizontalOverflow(page);
  const screenShot = await captureVerificationScreenshot(page, testInfo, "computer-screen");
  expect(fs.statSync(screenShot).size).toBeGreaterThan(1000);

  // Switch to Terminal tab (xterm.js PTY)
  await page.getByTestId("computer-tab-terminal").click();
  await expect(page.getByTestId("computer-terminal")).toBeVisible({ timeout: 10_000 });
  await expect(page.getByTestId("computer-terminal")).toContainText("kbots-sandbox", {
    timeout: 10_000,
  });
  await page.getByTestId("computer-terminal").click();
  await page.keyboard.type("echo pty_ok", { delay: 15 });
  await page.keyboard.press("Enter");
  await expect(page.getByTestId("computer-terminal")).toContainText("pty_ok", {
    timeout: 10_000,
  });

  await assertNoHorizontalOverflow(page);
  const termShot = await captureVerificationScreenshot(page, testInfo, "computer-terminal");
  expect(fs.statSync(termShot).size).toBeGreaterThan(1000);

  // Switch to Files tab -> Create, Edit, Save, Delete
  await page.getByTestId("computer-tab-files").click();
  await expect(page.getByTestId("computer-files")).toBeVisible();
  await page.getByTestId("new-file-input").fill("notes.txt");
  await page.getByTestId("computer-files").locator('button[type="submit"]').click();
  await expect(page.getByRole("button", { name: /notes\.txt/ }).first()).toBeVisible({
    timeout: 10_000,
  });

  await page.getByRole("button", { name: /notes\.txt/ }).first().click();
  await expect(page.getByTestId("file-editor-textarea")).toBeVisible({ timeout: 10_000 });
  await page.getByTestId("file-editor-textarea").fill("Hello from kbots Computer!");
  await page.getByRole("button", { name: "Save" }).click();

  await assertNoHorizontalOverflow(page);
  const filesShot = await captureVerificationScreenshot(page, testInfo, "computer-files");
  expect(fs.statSync(filesShot).size).toBeGreaterThan(1000);

  // Delete file
  await page.getByRole("button", { name: "Delete notes.txt" }).click();
  await expect(page.getByRole("button", { name: /notes\.txt/ })).toHaveCount(0, {
    timeout: 10_000,
  });
});

test("routines & integrations: bot creates routine, run now, local emulator slack & subscriptions", async ({
  page,
}, testInfo) => {
  const isMobile = testInfo.project.name.includes("mobile");
  const tag = isMobile ? "Mobile" : "Desktop";
  const botName = `OpsBot ${tag}`;
  const routineName = `Checkin ${tag}`;

  await page.goto("/");
  await createBotViaUi(page, isMobile, botName);

  // Bot creates a routine via internal MCP during chat
  await page
    .getByTestId("chat-input")
    .fill(
      `Schedule routine [call:kbots.routines_create name="${routineName}" trigger_type="cron" cron_expr="0 9 * * *" prompt="Daily check ok"]`,
    );
  await page.getByTestId("chat-send-btn").click();
  await expect(page.getByTestId("tool-call-card").first()).toBeVisible({ timeout: 20_000 });
  await expect(page.getByTestId("chat-stop-btn")).toHaveCount(0, { timeout: 20_000 });

  // Switch to Routines panel and verify bot-created routine badge
  if (isMobile) {
    await page.getByTestId("mobile-tab-routines").click();
    await page.getByTestId("mobile-subtab-routines").click();
  } else {
    await page.getByTestId("right-tab-routines").click();
  }
  await expect(page.getByTestId("routines-panel")).toContainText(routineName, {
    timeout: 15_000,
  });
  await expect(page.getByTestId("routine-created-by-bot").first()).toBeVisible();

  // Trigger Run Now and verify run succeeds
  await page.getByTestId("run-routine-now-btn").first().click();
  await expect(page.getByTestId("routine-run-item").first()).toContainText("succeeded", {
    timeout: 20_000,
  });

  await assertNoHorizontalOverflow(page);
  const routinesShot = await captureVerificationScreenshot(page, testInfo, "routines");
  expect(fs.statSync(routinesShot).size).toBeGreaterThan(1000);

  // Navigate to Integrations -> Create Local Slack Emulator integration -> Test Connection -> Add Subscription
  if (isMobile) {
    await page.getByTestId("mobile-tab-settings").click();
    await page.getByTestId("mobile-settings-integrations").click();
  } else {
    await page.getByTestId("nav-integrations").click();
  }
  await expect(page.getByTestId("integrations-page")).toBeVisible();

  await page.getByTestId("add-integration-btn").click();
  await page.getByTestId("integration-kind-select").selectOption("slack");
  await page.getByTestId("use-local-emulator-btn").click();
  await page.getByTestId("integration-name-input").fill(`Slack Emu ${tag}`);
  await page.getByTestId("save-integration-btn").click();

  const slackCard = page
    .getByTestId("integration-card")
    .filter({ hasText: `Slack Emu ${tag}` })
    .first();
  await expect(slackCard).toBeVisible({ timeout: 10_000 });

  // Test Connection
  await slackCard.getByRole("button", { name: "Test Connection" }).click();
  await expect(slackCard.getByTestId("integration-test-result")).toContainText("slack_post_message", {
    timeout: 10_000,
  });

  // Add Event-to-Routine Subscription
  await slackCard.getByRole("button", { name: "Subscribe" }).click();
  await expect(slackCard.getByTestId("subscription-item").first()).toContainText("app_mention", {
    timeout: 10_000,
  });

  await assertNoHorizontalOverflow(page);
  const intShot = await captureVerificationScreenshot(page, testInfo, "integrations");
  expect(fs.statSync(intShot).size).toBeGreaterThan(1000);

  // Navigate to System Settings -> Verify probes & capture screenshot
  if (isMobile) {
    await page.getByTestId("mobile-settings-system").click();
  } else {
    await page.getByTestId("nav-system").click();
  }
  await expect(page.getByRole("banner").getByText("System Settings")).toBeVisible();
  await assertNoHorizontalOverflow(page);
  const sysShot = await captureVerificationScreenshot(page, testInfo, "system-settings");
  expect(fs.statSync(sysShot).size).toBeGreaterThan(1000);
});
