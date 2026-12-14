import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { test as base, expect, type Page, type TestInfo } from "@playwright/test";

const e2eDir = path.dirname(fileURLToPath(import.meta.url));

export const test = base.extend<{
  guardrails: { consoleErrors: string[]; pageErrors: string[] };
}>({
  guardrails: [
    async ({ page }, use) => {
      const consoleErrors: string[] = [];
      const pageErrors: string[] = [];

      page.on("console", (msg) => {
        if (msg.type() === "error") {
          consoleErrors.push(msg.text());
        }
      });
      page.on("pageerror", (err) => {
        pageErrors.push(err.message);
      });

      await use({ consoleErrors, pageErrors });

      expect(pageErrors, `Uncaught page errors:\n${pageErrors.join("\n")}`).toEqual([]);
      expect(consoleErrors, `Console errors:\n${consoleErrors.join("\n")}`).toEqual([]);
    },
    { auto: true },
  ],
});

export { expect };

export async function assertNoHorizontalOverflow(page: Page): Promise<void> {
  const dims = await page.evaluate(() => ({
    scrollWidth: document.documentElement.scrollWidth,
    innerWidth: window.innerWidth,
  }));
  expect(
    dims.scrollWidth,
    `Horizontal overflow detected: scrollWidth=${dims.scrollWidth} > innerWidth=${dims.innerWidth}`,
  ).toBeLessThanOrEqual(dims.innerWidth);
}

export async function captureVerificationScreenshot(
  page: Page,
  testInfo: TestInfo,
  name: string,
): Promise<string> {
  const folder = testInfo.project.name.includes("mobile") ? "mobile" : "desktop";
  const outDir = path.join(e2eDir, "screenshots", folder);
  fs.mkdirSync(outDir, { recursive: true });
  const filePath = path.join(outDir, `${name}.png`);
  await page.screenshot({ path: filePath, fullPage: true });
  return filePath;
}
