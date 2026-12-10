// Signs in to Warder in Chromium, Firefox and WebKit, the engine of Safari, sends a form on a page of the Extension
// that leads to another site, and prints where each browser ended up.
import { chromium, firefox, webkit } from "playwright";

const { WARDER, EMAIL, PASSWORD } = process.env;

const browsers = [
  // Here Warder has a private address, which Chromium keeps public sites away from.
  ["chromium", chromium, ["--no-sandbox", "--disable-features=LocalNetworkAccessChecks"]],
  ["firefox", firefox, []],
  ["webkit", webkit, []],
];

for (const [name, type, args] of browsers) {
  // Firefox warns of a password field on a page without TLS in a pop-up of its own, which can take a click or a key.
  const firefoxUserPrefs = { "security.insecure_field_warning.contextual.enabled": false };
  const browser = await type.launch({ args, firefoxUserPrefs });
  const page = await browser.newPage();
  page.on("console", (message) => console.log(`${name} console: ${message.text()}`));
  try {
    await page.goto(`${WARDER}/sign-in`);
    await page.locator('input[name="email"]').fill(EMAIL);
    await page.locator('input[name="password"]').fill(PASSWORD);
    await Promise.all([page.waitForURL((url) => url.pathname === "/"), page.getByRole("button", { name: "Sign in" }).click()]);
    await page.goto(`${WARDER}/billing`);
    await page.getByRole("button", { name: "Pay" }).click();
    await page.waitForLoadState("load");
    // A browser that blocks the redirect stays, or shows an error page of its own.
    await page.waitForFunction(() => document.querySelector("h1")?.textContent === "Paid", null, { timeout: 10000 });
  } catch (error) {
    console.log(`${name} failed: ${error.message.split("\n")[0]}`);
    const shown = await page.locator("main").innerText().catch(() => "");
    console.log(`${name} shows: ${shown.replace(/\s+/g, " ").slice(0, 300)}`);
  }
  console.log(`${name} ended at ${page.url()}`);
  await browser.close();
}
console.log("done");
