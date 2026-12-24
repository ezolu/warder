// Shows a tooltip while the pointer is over its control or the keyboard's focus is
// on it, and while the pointer is over the tooltip itself. Escape hides it. The
// control names it in aria-describedby, so it is read out as well as seen.
// Tooltips that are added later need nothing more.
import { followToggle } from "../../anchor.js";
/** The tooltip of a control, if it has one. */
function tooltipOf(control) {
    for (const id of control?.getAttribute("aria-describedby")?.split(/\s+/) ?? []) {
        const found = document.getElementById(id);
        if (found?.matches(".ink-tooltip[popover]"))
            return found;
    }
    return null;
}
const hiding = new WeakMap();
export function showTooltip(tooltip, control) {
    clearTimeout(hiding.get(tooltip));
    if (tooltip.matches(":popover-open"))
        return;
    tooltip.showPopover();
    // A tooltip only describes its control, which may say whether it opens something else.
    followToggle(tooltip, control, true, { side: "above", align: "center" }, false);
}
/** Soon, so that the pointer can move from the control onto the tooltip. */
export function hideTooltip(tooltip, at = 100) {
    clearTimeout(hiding.get(tooltip));
    const hide = () => {
        if (!tooltip.matches(":popover-open"))
            return;
        followToggle(tooltip, null, false, { side: "above" }, false);
        tooltip.hidePopover();
    };
    if (at === 0)
        hide();
    else
        hiding.set(tooltip, window.setTimeout(hide, at));
}
const controlUnder = (target) => target.closest?.("[aria-describedby]") ?? null;
document.addEventListener("pointerover", (event) => {
    const over = event.target;
    const tooltip = over.closest?.(".ink-tooltip") ?? null;
    if (tooltip)
        return clearTimeout(hiding.get(tooltip));
    const control = controlUnder(over);
    const found = tooltipOf(control);
    if (found)
        showTooltip(found, control);
});
document.addEventListener("pointerout", (event) => {
    const from = event.target;
    const tooltip = from.closest?.(".ink-tooltip") ?? tooltipOf(controlUnder(from));
    const to = event.relatedTarget;
    if (!tooltip || tooltip.contains(to) || tooltipOf(controlUnder(to)) === tooltip)
        return;
    hideTooltip(tooltip);
});
document.addEventListener("focusin", (event) => {
    const control = event.target;
    const found = tooltipOf(control);
    if (found && control.matches(":focus-visible"))
        showTooltip(found, control);
});
document.addEventListener("focusout", (event) => {
    const found = tooltipOf(event.target);
    if (found)
        hideTooltip(found, 0);
});
document.addEventListener("keydown", (event) => {
    if (event.key !== "Escape")
        return;
    for (const tooltip of document.querySelectorAll(".ink-tooltip:popover-open")) {
        hideTooltip(tooltip, 0);
        // Escape hides the tooltip alone, and leaves a dialog around it open.
        event.preventDefault();
    }
});
