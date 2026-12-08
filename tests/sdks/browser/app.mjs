// Opens a page in Chromium, which sends what the test asks for on standard input.
import { writeFileSync } from "node:fs";
import { createInterface } from "node:readline";
import { build } from "esbuild";
import { chromium } from "playwright";

const { DSN, MODE, SNIPPET } = process.env;
const ORIGIN = "http://shop.example.com";

let init = "init.mjs";
if (MODE === "snippet") {
  init = "snippet.mjs";
  writeFileSync(init, SNIPPET);
}
const bundle = await build({
  stdin: { contents: `import "./${init}"; import "./page.mjs";`, resolveDir: "." },
  bundle: true,
  define: { DSN: JSON.stringify(DSN), MODE: JSON.stringify(MODE) },
  write: false,
});

const browser = await chromium.launch({
  args: [
    "--no-sandbox",
    // Here Warder has a private address, which Chromium keeps public sites away from.
    "--disable-features=LocalNetworkAccessChecks",
  ],
});
const page = await browser.newPage();
// The SDK describes the computer in what it sends. Captures are public, so it sees a made-up one.
await page.addInitScript(() => {
  const MB = 1024 ** 2;
  const memory = { jsHeapSizeLimit: 1024 * MB, totalJSHeapSize: 10 * MB, usedJSHeapSize: 8 * MB };
  Object.defineProperty(performance, "memory", { value: memory });
  Object.defineProperty(navigator, "hardwareConcurrency", { value: 2 });
  Object.defineProperty(navigator, "deviceMemory", { value: 4 });
});
page.on("console", (message) => console.log("console:", message.text()));
page.on("pageerror", (error) => console.log("error:", error));
await page.route(`${ORIGIN}/**`, (route) => {
  const isScript = new URL(route.request().url()).pathname === "/shop.js";
  return route.fulfill({
    contentType: isScript ? "text/javascript" : "text/html",
    headers: { "Document-Policy": "js-profiling" },
    body: isScript
      ? bundle.outputFiles[0].text
      : `<!doctype html><title>Shop</title><h1>Cart</h1><script src="/shop.js"></script>`,
  });
});
await page.goto(`${ORIGIN}/cart`);
// The SDK sends a session by itself.
await page.evaluate(() => window.flush());
console.log("ready");
for await (const step of createInterface({ input: process.stdin })) {
  await page.evaluate((step) => window.take(step), step);
  console.log("done");
}
await browser.close();
