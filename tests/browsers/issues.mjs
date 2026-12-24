// Signs in to Warder in Chromium, Firefox and WebKit, the engine of Safari, and goes through the list of all Issues with
// its keyboard shortcuts, as wide as a computer: to the next Issue and back, its preview beside the list, and selecting
// it. Prints what each browser saw.
import { chromium, firefox, webkit } from "playwright";

const { WARDER, EMAIL, PASSWORD } = process.env;

const browsers = [
  // Here Warder has a private address, which Chromium keeps public sites away from.
  ["chromium", chromium, ["--no-sandbox", "--disable-features=LocalNetworkAccessChecks"]],
  ["firefox", firefox, []],
  ["webkit", webkit, []],
];

// The title of the Issue whose row has the focus.
const focusedRow = (page) =>
  page.evaluate(() => document.activeElement.closest("li")?.querySelector("a[data-preview]")?.textContent);

// How far the page has scrolled, once it keeps still. WebKit scrolls to what gets the focus only after the key.
const scrolled = (page) =>
  page.evaluate(async () => {
    let last = scrollY;
    for (let same = 0; same < 5; ) {
      await new Promise(requestAnimationFrame);
      same = scrollY === last ? same + 1 : 0;
      last = scrollY;
    }
    return last;
  });

for (const [name, type, args] of browsers) {
  const browser = await type.launch({ args });
  const page = await browser.newPage({ viewport: { width: 1280, height: 800 } });
  const saw = (what) => console.log(`${name}: ${what}`);
  page.on("console", (message) => {
    // WebKit says so for the styles of its own drop-down lists, whatever the page does.
    const isWebKits = name === "webkit" && message.text().startsWith("Refused to apply a stylesheet because");
    if (message.type() === "error" && !isWebKits) saw(`console: ${message.text()}`);
  });
  page.on("pageerror", (error) => saw(`error: ${error.message}`));
  try {
    await page.goto(`${WARDER}/sign-in`);
    await page.locator('input[name="email"]').fill(EMAIL);
    await page.locator('input[name="password"]').fill(PASSWORD);
    // On a page without TLS, Firefox may open a pop-up of its own at a password field, which takes the next press of
    // the mouse.
    await page.keyboard.press("Escape");
    await Promise.all([page.waitForURL((url) => url.pathname === "/"), page.getByRole("button", { name: "Sign in" }).click()]);
    await page.goto(`${WARDER}/issues`);
    saw(`shortcuts are ${(await page.locator("[data-keys]").isVisible()) ? "listed" : "not listed"}`);
    for (const key of ["j", "j", "k"]) {
      await page.keyboard.press(key);
      saw(`${key} goes to ${await focusedRow(page)}`);
    }
    const before = await scrolled(page);
    await page.keyboard.press("Enter");
    await page.locator("#preview-title").waitFor();
    await page.waitForFunction(() => document.querySelector("[data-said]").textContent);
    saw(`Enter shows the preview of ${await page.locator("#preview-title").textContent()}`);
    saw(`the status says ${await page.locator("[data-said]").textContent()}`);
    saw(`the list ${(await scrolled(page)) === before ? "stays" : "moves"}`);
    saw(`the focus stays on ${await focusedRow(page)}`);
    await page.keyboard.press("x");
    saw(`x selects ${await page.locator('input[name="issue"]:checked').count()}`);
    await page.locator('input[name="q"]').focus();
    await page.keyboard.press("j");
    saw(`j in the search field types ${await page.locator('input[name="q"]').inputValue()}`);
  } catch (error) {
    saw(`failed: ${error.message.split("\n")[0]}`);
  }
  await browser.close();
}
console.log("done");
