// The lists of Issues, templates/issues/list.html: opens the preview beside the list without loading the page
// again, so that the list stays where it is. Without this script, and on a small screen, its links open pages.

const results = document.querySelector(".issue-results");
// Tells a screen reader what changed, as the focus stays in the list.
const said = results.querySelector("[data-said]");
// As in app.css, where the preview stands beside the list.
const isBeside = matchMedia("(min-width: 1152px)");

// If what someone did with an Issue was refused, the address is that of the form. Nobody could come back to it.
const here = new URL(results.dataset.address, location.href);
if (here.pathname !== location.pathname) history.replaceState(null, "", here);

const chosenIn = (address) => new URL(address).searchParams.get("preview");
let shown = chosenIn(location.href);
// Ends the request for a preview when another one is chosen.
let asking;

// The page at `address`, or nothing if it is not the list: the person is signed out, for example.
async function load(address, signal) {
  const answer = await fetch(address, { signal });
  const page = new DOMParser().parseFromString(await answer.text(), "text/html");
  return answer.ok && page.querySelector(".issue-results") ? page : undefined;
}

// Shows what the page at `address` has beside the list.
// `keepPlace` is called before the list changes, and returns what puts it back where it was.
async function show(address, keepPlace, loadInstead) {
  asking?.abort();
  const { signal } = (asking = new AbortController());
  const page = await load(address, signal).catch(() => undefined);
  if (signal.aborted) return;
  if (!page) return loadInstead();
  const chosen = chosenIn(address);
  const row = document.getElementById(`issue-${chosen ?? shown}`);
  const putBack = keepPlace(row);
  const old = results.querySelector(".preview");
  const hadFocus = old?.contains(document.activeElement);
  old?.remove();
  results.append(...page.querySelectorAll(".preview"));
  results.querySelector("[data-preview][aria-current]")?.removeAttribute("aria-current");
  if (chosen) row?.setAttribute("aria-current", "true");
  if (hadFocus) row?.focus({ preventScroll: true });
  putBack();
  shown = chosen;
  document.title = page.title;
  const title = results.querySelector("#preview-title")?.textContent;
  said.textContent = title ? `Preview: ${title}` : "Preview closed";
}

// The list gets narrower or wider, and so its rows move. The one that was chosen stays where it is.
function keepRow(row) {
  const top = () => row?.getBoundingClientRect().top ?? 0;
  const before = top();
  return () => scrollBy({ top: top() - before, behavior: "instant" });
}

// The browser has gone back to where the page was when it looked as it will now.
function keepScroll() {
  const top = scrollY;
  return () => scrollTo({ top, behavior: "instant" });
}

results.addEventListener("click", (event) => {
  const link = event.target.closest("a[data-preview]");
  // With a key, it opens in another tab or window.
  const hasKey = event.ctrlKey || event.metaKey || event.shiftKey || event.altKey;
  if (!link || hasKey || !isBeside.matches) return;
  event.preventDefault();
  const keepPlace = (row) => {
    // Now, because the browser notes where the list was. And without the row in the address, to which it would
    // scroll on the way back.
    if (chosenIn(link.href) !== shown) history.pushState(null, "", link.href.split("#")[0]);
    return keepRow(row);
  };
  show(link.href, keepPlace, () => location.assign(link.href));
});

// Back and forward. A link within the page comes here, too, and changes nothing.
addEventListener("popstate", () => {
  if (chosenIn(location.href) !== shown) show(location.href, keepScroll, () => location.reload());
});
