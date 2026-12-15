import { assertNoHorizontalOverflow, expect, test } from "./fixtures";

test("skills: platform CRUD, extra files, bot toggle, editor link, slash autocomplete, and delete confirmation", async ({
  page,
  request,
}, testInfo) => {
  test.skip(testInfo.project.name.includes("mobile"), "Desktop flow test");

  // Ensure at least one bot exists via API
  const botRes = await request.post("/api/bots", {
    data: {
      name: `Skills E2E Bot ${Date.now()}`,
      sandbox_provider: "none",
    },
  });
  expect(botRes.status()).toBe(201);
  const bot = (await botRes.json()) as { id: string; name: string };

  const skillSlug = `e2e-skill-${Date.now().toString(36)}`;

  // 1. Navigate to platform Skills page via sidebar
  await page.goto(`/bots/${bot.id}`);
  await page.getByTestId("nav-skills").click();
  await expect(page.getByTestId("skills-page")).toBeVisible();
  await assertNoHorizontalOverflow(page);

  // 2. Create a new skill with guided fields + staged supporting file
  await page.getByTestId("new-skill-btn").click();
  await page.getByTestId("skill-name-input").fill(skillSlug);
  await page
    .getByTestId("skill-description-input")
    .fill("Automates E2E verification checklists.");
  await page
    .getByTestId("skill-body-input")
    .fill("# E2E Checklist\n\nFollow references/checklist.md.");

  await page.getByTestId("skill-add-file-btn").click();
  await page.getByTestId("skill-new-file-path-input").fill("references/checklist.md");
  await page
    .getByTestId("skill-new-file-content-input")
    .fill("- Check status codes\n- Check workspace sync");
  await page.getByTestId("skill-new-file-save-btn").click();
  await expect(page.getByTestId("skill-file-row-references/checklist.md")).toBeVisible();

  await page.getByTestId("skill-save-btn").click();
  await expect(page.getByTestId(`skill-list-item-${skillSlug}`)).toBeVisible();

  // Switch to Raw SKILL.md mode and verify YAML frontmatter + body are synced
  await page.getByTestId("skill-mode-raw").click();
  await expect(page.getByTestId("skill-raw-input")).toContainText(`name: ${skillSlug}`);
  await expect(page.getByTestId("skill-raw-input")).toContainText("# E2E Checklist");

  // 3. Go back to the bot, open the Skills right-pane tab, toggle skill ON
  await page.goto(`/bots/${bot.id}`);
  await page.getByTestId("right-tab-skills").click();
  await expect(page.getByTestId("bot-skills-panel")).toBeVisible();

  const skillRow = page.getByTestId(`bot-skill-row-${skillSlug}`);
  await expect(skillRow).toBeVisible();
  const toggle = skillRow.getByRole("switch");
  await expect(toggle).not.toBeChecked();
  await toggle.click();
  await expect(toggle).toBeChecked();

  // 4. Verify `/skill-name` autocomplete appears in ChatPanel composer
  const chatInput = page.getByTestId("chat-input");
  await chatInput.click();
  await chatInput.fill(`/${skillSlug.slice(0, 6)}`);
  await expect(page.getByTestId("skill-slash-autocomplete")).toBeVisible();
  await page.getByTestId(`skill-slash-option-${skillSlug}`).click();
  await expect(chatInput).toHaveValue(`/${skillSlug} `);

  // 5. Click the edit link from the Bot Skills tab -> opens the skill directly in Skills editor
  await page.getByTestId(`bot-skill-edit-link-${skillSlug}`).click();
  await expect(page.getByTestId("skills-page")).toBeVisible();
  await expect(page.getByTestId("skill-name-input")).toHaveValue(skillSlug);

  // 6. Delete skill -> confirmation dialog warns about impacted bot, then removes it
  await page.getByTestId("skill-editor-delete-btn").click();
  const deleteDialog = page.getByTestId("delete-skill-dialog");
  await expect(deleteDialog).toBeVisible();
  await expect(deleteDialog).toContainText(bot.name);
  await page.getByTestId("confirm-delete-skill-btn").click();
  await expect(deleteDialog).not.toBeVisible();
  await expect(page.getByTestId(`skill-list-item-${skillSlug}`)).not.toBeVisible();

  // Clean up test bot
  await request.delete(`/api/bots/${bot.id}`);
});
