// The lists of Issues, templates/issues/list.html: keys to go through a list. The page lists them, once this runs.

const typing = (element) =>
  element.closest("select, textarea, [contenteditable]") ||
  (element.matches("input") && !["checkbox", "radio", "button", "submit"].includes(element.type));

addEventListener("keydown", (event) => {
  if (event.defaultPrevented || event.ctrlKey || event.metaKey || event.altKey || typing(event.target)) return;
  const rows = [...document.querySelectorAll(".issues > li")];
  const at = rows.indexOf(document.activeElement?.closest(".issues > li"));
  if (event.key === "j" || event.key === "k") {
    const next = at < 0 ? 0 : Math.max(0, Math.min(rows.length - 1, at + (event.key === "j" ? 1 : -1)));
    rows[next]?.querySelector("a[data-preview]").focus();
  } else if (event.key === "x" && at >= 0) {
    rows[at].querySelector("[type=checkbox]")?.click();
  } else {
    return;
  }
  event.preventDefault();
});

for (const keys of document.querySelectorAll("[data-keys]")) keys.hidden = false;
