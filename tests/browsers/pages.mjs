// Opens every page that Warder's tests reached, as they reached it, in Chromium, Firefox and WebKit, the engine of
// Safari, at the width of a phone and of a computer, light and dark. Chromium also opens them where the side column
// begins, and on a phone with everything open that opens. It says what fails:
//
// - the whole page scrolls sideways;
// - with the Tab key, something cannot be reached, or has the focus without showing it, out of sight or under
//   something else;
// - the page does not follow the system's light or dark, unless the person chose one;
// - axe-core, a check of accessibility, finds something;
// - the browser blocks something by the content security policy, or reports an error;
// - something is asked of another site.
//
// The pages come as Warder sent them, in the file `PAGES`, and each is given to the browser at its own address. All
// else, as the stylesheet, comes from the server that sent the page, on its port of the host `WARDER`. Scripts are
// blocked, as without JavaScript, except in passes of their own over the pages that have one, and where everything is
// open. With `SHOTS`, a picture of each page is saved there. `ONLY` names one pass, such as `webkit-phone-light`, and
// `ADDRESS` a part of the address of the pages to open.
import { chromium, firefox, webkit } from "playwright";
import { readFile } from "node:fs/promises";
import { createRequire } from "node:module";

const { WARDER, PAGES, SHOTS, ONLY, ADDRESS } = process.env;
const axe = await readFile(createRequire(import.meta.url).resolve("axe-core/axe.min.js"), "utf8");
const pages = JSON.parse(await readFile(PAGES, "utf8"));

const engines = { chromium, firefox, webkit };
const launching = {
  // Here Warder has a private address, which Chromium keeps public sites away from.
  chromium: ["--no-sandbox", "--disable-features=LocalNetworkAccessChecks"],
  firefox: [],
  webkit: [],
};
// A small phone, the narrowest window that has the side column, and a computer.
const viewports = {
  phone: { width: 360, height: 740 },
  tablet: { width: 768, height: 1024 },
  computer: { width: 1280, height: 800 },
};
// What each browser does. axe-core runs in Chromium, at each width, light and dark on a phone and a computer, and with
// the scripts on the pages that have one. Each browser goes through every page with the Tab key on a phone and a
// computer. All look at the width, the theme and the console. With `opened`, a page is looked at with every section
// open, then with each menu, then with "More", and has its scripts, as one of them brings a section.
const passes = [
  { engine: "chromium", at: "phone", theme: "light", axe: true, keys: true },
  { engine: "chromium", at: "computer", theme: "dark", axe: true, keys: true },
  { engine: "chromium", at: "phone", theme: "dark", axe: true },
  { engine: "chromium", at: "computer", theme: "light", axe: true },
  { engine: "chromium", at: "tablet", theme: "light", axe: true, keys: true },
  { engine: "chromium", at: "phone", theme: "light", opened: true, axe: true, keys: true },
  { engine: "chromium", at: "phone", theme: "light", scripts: true, axe: true, keys: true },
  { engine: "chromium", at: "computer", theme: "light", scripts: true, axe: true, keys: true },
  { engine: "firefox", at: "phone", theme: "dark", keys: true },
  { engine: "firefox", at: "computer", theme: "light", keys: true },
  { engine: "webkit", at: "phone", theme: "light", keys: true },
  { engine: "webkit", at: "computer", theme: "dark", keys: true },
];
const nameOf = ({ engine, at, theme, scripts, opened }) =>
  [engine, at, theme, scripts && "scripts", opened && "opened"].filter(Boolean).join("-");

// What can have the focus with the Tab key, in the order of the document, as the browser finds it.
function focusable() {
  const selector = "a[href], button, input:not([type=hidden]), select, textarea, summary, [tabindex]";
  return [...document.querySelectorAll(selector)].filter((element) => {
    if (element.disabled || element.closest("[inert]") || element.getAttribute("tabindex") === "-1") return false;
    // A summary is reached only if it is the first of its details.
    if (element.tagName === "SUMMARY" && element.parentElement.querySelector(":scope > summary") !== element) {
      return false;
    }
    if (!element.checkVisibility({ visibilityProperty: true })) return false;
    // Of a group of radio buttons, the one that is checked, or else the first.
    if (element.type === "radio") {
      const group = [...(element.form ?? document).querySelectorAll(`input[type=radio][name="${element.name}"]`)];
      return element === (group.find((radio) => radio.checked) ?? group[0]);
    }
    return true;
  });
}

// Says what has the focus, and how it is shown. Runs in the page.
function focused() {
  const element = document.activeElement;
  // Out of the page, as after its last link: the browser has the focus.
  if (!document.hasFocus()) return { left: true };
  if (!element || element === document.body || element === document.documentElement) return null;
  const describe = (element) => {
    const text = (element.getAttribute("aria-label") || element.textContent || element.value || "").trim();
    const name = element.getAttribute("name");
    return `${element.tagName.toLowerCase()}${name ? `[name=${name}]` : ""} "${text.replace(/\s+/g, " ").slice(0, 40)}"`;
  };
  // The ring may be on the element, or on the label or box around it. A shadow that is always there, as that of a menu, is
  // none.
  const rings = (element) => {
    const { outlineStyle, outlineWidth, boxShadow } = getComputedStyle(element);
    const isShadow = boxShadow !== "none" && boxShadow !== window.__checks.shadows.get(element);
    return (outlineStyle !== "none" && parseFloat(outlineWidth) >= 2) || isShadow;
  };
  let ringed = false;
  for (let at = element, up = 0; at && up < 3; at = at.parentElement, up++) {
    if (rings(at)) ringed = true;
  }
  const box = element.getBoundingClientRect();
  const inSight = box.width > 0 && box.height > 0 && box.bottom > 0 && box.right > 0 && box.top < innerHeight &&
    box.left < innerWidth;
  // Whatever is at its middle, within the window, should be it, or a part of it, or what holds it.
  const x = Math.min(Math.max(box.left + box.width / 2, 1), innerWidth - 2);
  const y = Math.min(Math.max(box.top + Math.min(box.height / 2, 8), 1), innerHeight - 2);
  const on = document.elementFromPoint(x, y);
  const label = element.labels?.[0];
  const covered = inSight && on && !element.contains(on) && !on.contains(element) && !label?.contains(on)
    ? describe(on)
    : null;
  const where = `${Math.round(box.top)} to ${Math.round(box.bottom)} of ${innerHeight}, scrolled to ${Math.round(scrollY)} of ${document.documentElement.scrollHeight}`;
  return { index: window.__checks.found.indexOf(element), what: describe(element), ringed, inSight, covered, where };
}

// Goes through the page with the Tab key, or only through `panel`, from what has just opened it.
async function tabThrough(page, problem, panel = null) {
  // Keys go to the page in front, and so does the focus.
  await page.bringToFront();
  // Until the browser has scrolled to the fragment of the address, and has given a field its autofocus, which some do
  // a few frames after the page has loaded.
  await page.evaluate(async () => {
    const now = () => `${scrollY} ${document.activeElement?.outerHTML.slice(0, 100)}`;
    let last = now();
    for (let same = 0, frames = 0; same < 5 && frames < 60; frames++) {
      await new Promise(requestAnimationFrame);
      same = now() === last ? same + 1 : 0;
      last = now();
    }
  });
  const total = await page.evaluate((panel) => {
    const found = window.__checks.focusable().filter((element) => !panel || panel.contains(element));
    const around = found.flatMap((it) => [it, it.parentElement, it.parentElement.parentElement]);
    window.__checks.found = found;
    window.__checks.shadows = new Map(around.map((it) => it && [it, getComputedStyle(it).boxShadow]).filter(Boolean));
    if (panel) return found.length;
    // From the top of the page, wherever the focus and the page are now, as with an autofocus field or a fragment in the
    // address. WebKit would keep the place of the fragment, as long as nothing else scrolls.
    scrollTo(0, 0);
    const start = document.createElement("span");
    start.tabIndex = -1;
    document.body.prepend(start);
    start.focus();
    start.remove();
    return found.length;
  }, panel);
  const isFirefox = page.context().browser().browserType().name() === "firefox";
  const reached = new Set();
  let first;
  let last;
  let stuck = 0;
  // A field for a date and time takes the focus once for each of its parts.
  for (let presses = 0; presses < 2 * total + 20; presses++) {
    await page.keyboard.press("Tab");
    let now = await page.evaluate(() => window.__checks.focused());
    // Past the last of the panel, which may cover what comes next.
    if (panel && now?.index === -1) break;
    // Some browsers scroll to it a few frames later.
    for (let frames = 0; now && !now.left && (!now.inSight || now.covered) && frames < 60; frames++) {
      now = await page.evaluate(async () => {
        await new Promise(requestAnimationFrame);
        return window.__checks.focused();
      });
    }
    // Firefox, run by Playwright, does not always scroll to the focus, nor let it leave the page after its last link.
    // What sticks out of sight even then is hidden, and what is still under a bar has no room kept for that bar.
    if (now && !now.left && (!now.inSight || (now.covered && isFirefox))) {
      now = await page.evaluate(() => {
        document.activeElement.scrollIntoView({ block: "nearest" });
        return window.__checks.focused();
      });
    }
    if (now?.left && reached.size) break;
    if (!now || now.left) continue;
    // A field for a date and time keeps it for each of its parts, but not for ten presses.
    stuck = now.index === last ? stuck + 1 : 0;
    if (now.index === first || stuck > 10) break;
    last = now.index;
    first ??= now.index;
    if (now.index >= 0) reached.add(now.index);
    if (!now.ringed) problem(`the focus does not show on ${now.what}`);
    if (!now.inSight) problem(`${now.what} has the focus out of sight, at ${now.where}`);
    if (now.covered) problem(`${now.what} has the focus under ${now.covered}`);
  }
  const missed = await page.evaluate(
    (reached) =>
      window.__checks.found
        .map((element, index) => [element, index])
        .filter(([, index]) => !reached.includes(index))
        .map(([element]) => `${element.tagName.toLowerCase()} "${(element.textContent || element.name || "").trim().slice(0, 40)}"`),
    [...reached],
  );
  for (const what of missed) problem(`the Tab key never reaches ${what}`);
}

const statusText = (status) => ({ 404: "Not Found", 409: "Conflict", 410: "Gone", 422: "Unprocessable Entity" })[status];

// Says what of the page, or of the `panel` that is open over it, is too wide, and what axe-core finds there.
async function look(page, pass, problem, panel = null) {
  // A colour on its way to another has the contrast of neither.
  await page.evaluate(async () => {
    const ending = document.getAnimations().filter((it) => it.effect.getComputedTiming().endTime !== Infinity);
    await Promise.allSettled(ending.map((it) => it.finished));
  });
  const wide = await page.evaluate((panel) => {
    const sticksOut = [...(panel ?? document.body).querySelectorAll("*")]
      .filter((element) => element.getBoundingClientRect().right > innerWidth + 1)
      .filter((element) => element.checkVisibility())
      .filter((element) => ![...element.children].some((child) => child.getBoundingClientRect().right > innerWidth + 1))
      .slice(0, 3)
      .map((element) => `${element.tagName.toLowerCase()}.${[...element.classList].join(".")}`);
    const box = panel?.getBoundingClientRect();
    return {
      scrollsSideways: document.documentElement.scrollWidth > innerWidth,
      sticksOut,
      // What is beyond the left edge cannot even be scrolled to.
      panelIsCut: box && (box.left < 0 || box.right > innerWidth + 1),
      panelScrolls: panel && panel.scrollWidth > panel.clientWidth,
    };
  }, panel);
  if (wide.scrollsSideways) problem(`scrolls sideways: ${wide.sticksOut.join(", ")}`);
  if (wide.panelIsCut) problem("it sticks out of the window");
  if (wide.panelScrolls) problem("it scrolls sideways in itself");
  if (!pass.axe) return;
  const found = await page.evaluate(
    (panel) =>
      window.axe.run(panel ?? document, {
        runOnly: { type: "tag", values: ["wcag2a", "wcag2aa", "wcag21a", "wcag21aa", "wcag22aa", "best-practice"] },
        resultTypes: ["violations"],
      }),
    panel,
  );
  for (const violation of found.violations) {
    // Whatever stays in sight as the page scrolls covers something, wherever it is scrolled to. That is no problem of
    // size, and the Tab key finds what it covers for good.
    const nodes = violation.nodes.filter(
      (node) => violation.id !== "target-size" || !node.failureSummary.includes("partially obscured"),
    );
    for (const node of nodes.slice(0, 3)) {
      const related = [...node.any, ...node.all].flatMap((check) => check.relatedNodes.map((it) => it.target.join(" ")));
      const near = related.length ? ` (near ${[...new Set(related)].slice(0, 3).join(", ")})` : "";
      problem(`axe ${violation.id}: ${violation.help}, at ${node.target.join(" ")}${near}: ${node.failureSummary.replace(/\s+/g, " ")}`);
    }
  }
}

// Looks at a page with everything open that opens: first its sections, all at once, then each menu, and "More" with the
// menu that is in it. These cover the page, so each is alone. They are opened by keyboard, and gone through from there.
async function lookOpened(page, pass, problem, shoot) {
  await page.evaluate(() => {
    for (const section of document.querySelectorAll("details:not(.menu)")) section.open = true;
  });
  const inSections = (text) => problem(`with its sections open: ${text}`);
  await look(page, pass, inSections);
  await shoot("-sections");
  if (pass.keys) await tabThrough(page, inSections);

  let number = 0;
  for (const opener of await page.$$(".menu > summary, [popovertarget]:not([popovertargetaction=hide])")) {
    if (!(await opener.isVisible())) continue;
    const text = (await opener.evaluate((opener) => opener.textContent)).trim().replace(/\s+/g, " ");
    const inPanel = (what) => problem(`with "${text}" open: ${what}`);
    await page.bringToFront();
    await opener.focus();
    await page.keyboard.press("Enter");
    const panel = await opener.evaluateHandle((opener) => {
      const panel = opener.popoverTargetElement ?? opener.nextElementSibling;
      for (const menu of panel.querySelectorAll("details")) menu.open = true;
      return panel;
    });
    if (await panel.isVisible()) {
      await look(page, pass, inPanel, panel);
      await shoot(`-menu-${(number += 1)}`);
      if (pass.keys) await tabThrough(page, inPanel, panel);
    } else {
      inPanel("nothing shows");
    }
    await opener.evaluate((opener) => {
      if (opener.popoverTargetElement) opener.popoverTargetElement.hidePopover();
      else opener.parentElement.open = false;
    });
  }
}

// One page, in one pass.
async function check(context, pass, number, sent) {
  const name = nameOf(pass);
  const problem = (text) => {
    problems += 1;
    console.log(`problem: ${name}: page ${number}, ${sent.address}: ${text}`);
  };
  const page = await context.newPage();
  page.on("console", (message) => {
    // The page's own status, such as 404, is no problem.
    const isOwnStatus = message.text().endsWith(`status of ${sent.status} (${statusText(sent.status)})`);
    // The stream of Logs is refused, as nobody is signed in here, and the page says so.
    const isStream = message.text().startsWith("EventSource's response has a MIME type (\"text/html\")");
    // WebKit says so for the styles of its own drop-down lists, and for the pictures of Playwright, too. What the page
    // itself has comes as a violation of the policy, below.
    const isWebKits = pass.engine === "webkit" && message.text().startsWith("Refused to apply a stylesheet because");
    if (message.type() === "error" && !isOwnStatus && !isStream && !isWebKits) problem(`console: ${message.text()}`);
  });
  page.on("pageerror", (error) => problem(`error: ${error.message}`));
  let isSent = false;
  await page.route("**/*", async (route) => {
    const request = route.request();
    const url = new URL(request.url());
    if (url.hostname !== WARDER) {
      problem(`asks another site for ${url.origin}`);
      return route.abort();
    }
    if (request.isNavigationRequest() && request.frame() === page.mainFrame()) {
      if (!isSent) {
        isSent = true;
        return route.fulfill({ status: sent.status, headers: sent.headers, body: sent.html });
      }
      problem(`leads to ${url.pathname}${url.search} by itself`);
      return route.abort();
    }
    if (!pass.scripts && !pass.opened && url.pathname.endsWith(".js")) {
      return route.fulfill({ status: 200, contentType: "text/javascript", body: "" });
    }
    return route.continue();
  });
  try {
    await page.goto(`http://${WARDER}:${sent.port}${sent.address}`, { waitUntil: "load" });
    const colours = await page.evaluate(() => {
      const background = getComputedStyle(document.body).backgroundColor.match(/\d+(\.\d+)?/g).map(Number);
      return {
        theme: document.documentElement.dataset.inkAppearance ?? "system",
        isDark: background[0] + background[1] + background[2] < 3 * 128,
      };
    });
    const theme = colours.theme === "system" ? pass.theme : colours.theme;
    if (colours.isDark !== (theme === "dark")) problem(`is not ${theme}`);
    if (pass.axe) await page.evaluate(axe);
    const shoot = async (part = "") => {
      if (!SHOTS) return;
      const path = `${SHOTS}/${String(number).padStart(3, "0")}-${name}${part}.png`;
      // A caret that is hidden would be a style of Playwright's in the page.
      await page.screenshot({ path, fullPage: !part.startsWith("-menu"), caret: "initial" });
    };
    if (pass.opened) {
      await lookOpened(page, pass, problem, shoot);
    } else {
      await look(page, pass, problem);
      await shoot();
      if (pass.keys) await tabThrough(page, problem);
    }
  } catch (error) {
    problem(`failed: ${error.message.split("\n")[0]}`);
  }
  await page.close();
}

let problems = 0;

// The same page, reached on another server, is checked once.
const seen = new Set();
const unique = [...pages.entries()].filter(([, sent]) => {
  if (ADDRESS && !sent.address.includes(ADDRESS)) return false;
  const same = sent.html.replace(/name="form_token" value="[^"]*"/g, "").replace(/\/o\/[\w-]+\//g, "/o/");
  return !seen.has(same) && seen.add(same);
});
const only = passes.filter((pass) => !ONLY || nameOf(pass) === ONLY);
if (!only.length) throw new Error(`No pass is called ${ONLY}`);
// A few browsers of each engine at once, each with one page at a time: a browser scrolls to what has the focus only in
// the page that it has in front.
await Promise.all(
  Object.entries(engines).map(async ([engineName, engine]) => {
    for (const pass of only.filter((pass) => pass.engine === engineName)) {
      const todo = unique.filter(([, sent]) => !pass.scripts || sent.html.includes("<script"));
      const working = Array.from({ length: 2 }, async () => {
        const browser = await engine.launch({ args: launching[engineName] });
        const context = await browser.newContext({ viewport: viewports[pass.at], colorScheme: pass.theme });
        // What the checks run in the page, where a script of the page's own could not bring them.
        await context.addInitScript({ content: `window.__checks = { focusable: ${focusable}, focused: ${focused} };` });
        await context.addInitScript(
          (pictures) =>
            document.addEventListener("securitypolicyviolation", (event) => {
              // WebKit styles its own drop-down lists so, whatever the page does.
              const isWebKits = event.violatedDirective === "style-src-attr" && event.target?.nodeName === "SELECT";
              // Playwright's own, for a picture.
              const isPlaywrights = pictures && event.violatedDirective === "style-src-elem" && event.target?.nodeName === "#document";
              if (isWebKits || isPlaywrights) return;
              console.error(`blocked ${event.blockedURI} by ${event.violatedDirective} on ${event.target?.nodeName}`);
            }),
          Boolean(SHOTS),
        );
        for (let next = todo.shift(); next; next = todo.shift()) await check(context, pass, ...next);
        await browser.close();
      });
      await Promise.all(working);
    }
  }),
);
console.log(`${unique.length} pages, ${problems} problems`);
