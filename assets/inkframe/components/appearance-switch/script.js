// Makes every appearance switch of the page work, and shows it: without this
// script the page follows the system, and the switch stays hidden. One listener
// serves the whole page. A switch that is added later is shown with
// setUpAppearanceSwitch.
import { getAppearance, onAppearanceChange, setAppearance } from "../../appearance.js";
import { turnArrows } from "../../radio-arrows.js";
const all = ".ink-appearance-switch";
function show(group) {
    for (const option of group.querySelectorAll("input")) {
        option.checked = option.value === getAppearance();
    }
}
/** Shows one switch, with the choice as it is now. */
export function setUpAppearanceSwitch(group) {
    show(group);
    group.hidden = false;
}
document.addEventListener("change", ({ target }) => {
    if (!(target instanceof HTMLInputElement) || !target.closest(all))
        return;
    const { value } = target;
    if (value === "light" || value === "dark" || value === "system")
        setAppearance(value);
});
// From right to left, the left arrow goes to the next choice in every browser.
document.addEventListener("keydown", (event) => {
    if (event.target.closest?.(all))
        turnArrows(event);
});
onAppearanceChange(() => document.querySelectorAll(all).forEach(show));
document.querySelectorAll(all).forEach(setUpAppearanceSwitch);
