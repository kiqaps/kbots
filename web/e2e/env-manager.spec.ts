import { assertNoHorizontalOverflow, expect, test } from "./fixtures";

test("env-manager: create environment-managing bot, manage workspace via chat, and toggle permission", async ({
  page,
}, testInfo) => {
  const isMobile = testInfo.project.name.includes("mobile");
  const suffix = isMobile ? "m" : "d";
  const managerName = `Env Admin ${suffix.toUpperCase()}`;
  const managerHandle = `env-admin-${suffix}`;
  const spawnedName = `Spawned Bot ${suffix.toUpperCase()}`;
  const spawnedHandle = `spawned-bot-${suffix}`;

  await page.goto("/");

  // Open New Bot dialog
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
  await page.fill("#bot-name", managerName);
  await page.getByTestId("bot-handle-input").fill(managerHandle);
  await page.fill("#bot-desc", "Manages the entire kbots environment");
  await page.fill("#bot-model", "gpt-4o-mini");
  await page.selectOption("#bot-sandbox", "none");

  // Enable "Manage kbots Environment" switch
  const envSwitch = page.getByTestId("bot-manages-environment-switch");
  await expect(envSwitch).toBeVisible();
  await envSwitch.click();
  await expect(page.getByTestId("bot-env-management-section")).toContainText("Full Admin Access");

  await page.getByTestId("bot-form").locator('button[type="submit"]').click();
  await expect(page.getByTestId("active-bot-name")).toHaveText(managerName);

  if (!isMobile) {
    await expect(page.getByTestId("active-bot-env-manager-badge")).toBeVisible();
  }
  await assertNoHorizontalOverflow(page);

  // Ask the environment-managing bot to create another bot via kbots_env.api_request
  const input = page.getByTestId("chat-input");
  const payload = JSON.stringify({
    name: spawnedName,
    slug: spawnedHandle,
    harness_type: "emulator",
    sandbox_provider: "none",
  });
  await input.fill(
    `[call:kbots_env.api_request method="POST" path="/api/bots" body=${JSON.stringify(payload)}]`,
  );
  await page.getByTestId("chat-send-btn").click();

  await expect(page.getByTestId("chat-msg-assistant")).toHaveCount(1, { timeout: 15_000 });
  await expect(page.getByTestId("chat-timeline")).toContainText(spawnedHandle, {
    timeout: 15_000,
  });

  // Verify the bot created by the environment manager appears in the sidebar
  if (isMobile) {
    await page.getByTestId("mobile-menu-btn").click();
    await expect(
      page.locator('[data-testid^="bot-item-"]', { hasText: spawnedName }),
    ).toBeVisible({ timeout: 15_000 });
    // Edit the environment-managing bot from drawer and disable manages_environment
    await page.getByRole("button", { name: `Edit ${managerName}`, exact: true }).click();
  } else {
    await expect(
      page.locator('[data-testid^="bot-item-"]', { hasText: spawnedName }),
    ).toBeVisible({ timeout: 15_000 });
    await page.getByRole("button", { name: `Edit ${managerName}`, exact: true }).click();
  }

  await expect(page.getByTestId("bot-form")).toBeVisible();
  await expect(page.getByTestId("bot-env-management-section")).toContainText("Full Admin Access");
  await page.getByTestId("bot-manages-environment-switch").click();
  await expect(page.getByTestId("bot-env-management-section")).not.toContainText(
    "Full Admin Access",
  );
  await page.getByTestId("bot-form").locator('button[type="submit"]').click();
  await expect(page.getByTestId("bot-form")).toBeHidden();

  if (!isMobile) {
    await expect(page.getByTestId("active-bot-env-manager-badge")).toBeHidden();
  }
});
