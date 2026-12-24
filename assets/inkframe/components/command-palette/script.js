// A command palette: a dialog with a search field over the commands, which the
// product supplies in its datalist. Its button opens it, as any dialog's does, and
// so does its keyboard shortcut, if it has one: data-ink-shortcut="Mod+K", where Mod
// is Command on Apple's computers and Control elsewhere. Choosing a command closes
// it, with the command's value as the dialog's returnValue.
import { describeShortcut, enhanceAll, isShortcut, onApple } from "../../combobox.js";
import { setInputValue } from "../../input-value.js";
import { openModal } from "../../overlay.js";
const selector = ".ink-command-palette .ink-combobox";
const apple = onApple();
/** Opens it afresh, with nothing typed and the focus in its field. */
function openPalette(dialog, trigger) {
    enhanceAll(dialog, ".ink-combobox");
    const input = dialog.querySelector(".ink-combobox input");
    if (input.value) {
        setInputValue(input, "");
        input.dispatchEvent(new Event("input", { bubbles: true }));
    }
    dialog.returnValue = "";
    openModal(dialog, trigger);
    input.focus();
}
enhanceAll(document, selector);
// Its button says the shortcut as this computer writes it.
for (const dialog of document.querySelectorAll("dialog.ink-command-palette")) {
    const shortcut = dialog.getAttribute("data-ink-shortcut");
    if (!shortcut)
        continue;
    const { aria, shown } = describeShortcut(shortcut, apple);
    for (const trigger of document.querySelectorAll(`[data-ink-opens="${CSS.escape(dialog.id)}"]`)) {
        trigger.setAttribute("aria-keyshortcuts", aria);
        const text = trigger.querySelector(".ink-command-palette-shortcut");
        if (text)
            text.textContent = shown;
    }
}
document.addEventListener("keydown", (event) => {
    if (event.defaultPrevented || event.repeat)
        return;
    for (const dialog of document.querySelectorAll("dialog.ink-command-palette")) {
        const shortcut = dialog.getAttribute("data-ink-shortcut");
        if (!shortcut || !isShortcut(shortcut, event, apple))
            continue;
        event.preventDefault();
        if (dialog.open)
            dialog.close();
        else
            openPalette(dialog, document.activeElement);
        return;
    }
});
// Its button is a dialog's. This opens it emptied first, before the dialog's script,
// which then finds it open and leaves it. The click goes on to the app's own listeners.
document.addEventListener("click", (event) => {
    const trigger = event.target.closest?.("[data-ink-opens]");
    const dialog = trigger && document.getElementById(trigger.getAttribute("data-ink-opens"));
    if (dialog instanceof HTMLDialogElement && dialog.matches(".ink-command-palette")) {
        openPalette(dialog, trigger);
    }
}, true);
document.addEventListener("ink-choose", (event) => {
    const dialog = event.target.closest("dialog.ink-command-palette");
    if (dialog instanceof HTMLDialogElement)
        dialog.close(event.detail);
});
