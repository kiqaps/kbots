import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { defineConfig } from "@playwright/test";

const webDir = path.dirname(fileURLToPath(import.meta.url));
const repoRoot = path.resolve(webDir, "..");

function resolveKbotsBin(): string {
  const fromEnv = process.env.KBOTS_BIN;
  if (fromEnv) {
    return path.isAbsolute(fromEnv) ? fromEnv : path.resolve(repoRoot, fromEnv);
  }
  const releaseBin = path.join(repoRoot, "target", "release", "kbots");
  if (fs.existsSync(releaseBin)) {
    return releaseBin;
  }
  const debugBin = path.join(repoRoot, "target", "debug", "kbots");
  if (fs.existsSync(debugBin)) {
    return debugBin;
  }
  return debugBin;
}

function resolveChromiumExecutable(): string | undefined {
  if (process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE_PATH) {
    return process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE_PATH;
  }
  for (const candidate of ["/usr/bin/chromium", "/usr/bin/chromium-browser", "/usr/bin/google-chrome"]) {
    if (fs.existsSync(candidate)) {
      return candidate;
    }
  }
  return undefined;
}

const kbotsBin = resolveKbotsBin();
const chromiumExecutable = resolveChromiumExecutable();
const runTmpDir = fs.mkdtempSync(path.join(os.tmpdir(), "kbots-e2e-"));
const webDistDir = path.join(webDir, "dist");

const appPort = Number(process.env.KBOTS_E2E_APP_PORT ?? 18300);
const authDesktopPort = Number(process.env.KBOTS_E2E_AUTH_DESKTOP_PORT ?? 18301);
const authMobilePort = Number(process.env.KBOTS_E2E_AUTH_MOBILE_PORT ?? 18302);

function serverCmd(port: number, dbName: string, extraFlags: string): string {
  const dbPath = path.join(runTmpDir, dbName);
  // When KBOTS_BIN is explicitly provided (e.g. compiled single release binary),
  // omit --web-dir so Playwright verifies the embedded rust-embed PWA directly.
  const webFlag =
    !process.env.KBOTS_BIN && fs.existsSync(webDistDir) ? `--web-dir "${webDistDir}"` : "";
  return `"${kbotsBin}" --no-auto-update serve --host 127.0.0.1 --port ${port} --db-path "${dbPath}" --emulator-mode ${extraFlags} ${webFlag}`;
}

export default defineConfig({
  testDir: "./e2e",
  fullyParallel: false,
  workers: 1,
  retries: 0,
  timeout: 45_000,
  reporter: [["list"]],
  use: {
    trace: "retain-on-failure",
    launchOptions: chromiumExecutable ? { executablePath: chromiumExecutable } : undefined,
  },
  webServer: [
    {
      command: serverCmd(appPort, "app.db", "--dev-no-auth"),
      url: `http://127.0.0.1:${appPort}/api/health`,
      reuseExistingServer: false,
      timeout: 30_000,
    },
    {
      command: serverCmd(authDesktopPort, "auth-desktop.db", ""),
      url: `http://127.0.0.1:${authDesktopPort}/api/health`,
      reuseExistingServer: false,
      timeout: 30_000,
    },
    {
      command: serverCmd(authMobilePort, "auth-mobile.db", ""),
      url: `http://127.0.0.1:${authMobilePort}/api/health`,
      reuseExistingServer: false,
      timeout: 30_000,
    },
  ],
  projects: [
    {
      name: "app-desktop",
      testMatch: /.*(?<!auth)\.spec\.ts/,
      use: {
        baseURL: `http://127.0.0.1:${appPort}`,
        viewport: { width: 1440, height: 900 },
      },
    },
    {
      name: "app-mobile",
      testMatch: /.*(?<!auth)\.spec\.ts/,
      use: {
        baseURL: `http://127.0.0.1:${appPort}`,
        viewport: { width: 390, height: 844 },
        hasTouch: true,
        isMobile: true,
      },
    },
    {
      name: "auth-desktop",
      testMatch: /.*auth\.spec\.ts/,
      use: {
        baseURL: `http://127.0.0.1:${authDesktopPort}`,
        viewport: { width: 1440, height: 900 },
      },
    },
    {
      name: "auth-mobile",
      testMatch: /.*auth\.spec\.ts/,
      use: {
        baseURL: `http://127.0.0.1:${authMobilePort}`,
        viewport: { width: 390, height: 844 },
        hasTouch: true,
        isMobile: true,
      },
    },
  ],
});
