/**
 * Gives the focus back to what had it before, once the overlay closes. A browser
 * mostly does so itself for a dialog; not every one does, and not for every overlay.
 */
export declare function returnFocus(overlay: HTMLElement, to: Element | null): void;
/**
 * Opens a dialog over the page. The focus moves into it and stays there, the page
 * behind it cannot be used, and the focus goes back to `trigger` when it closes.
 */
export declare function openModal(dialog: HTMLDialogElement, trigger?: Element | null): void;
/**
 * Toasts stay where they can be seen, pressed and heard. While a dialog is open the
 * page behind it cannot be used, so the toaster goes into the last dialog to open,
 * and into the top layer as a popover, where the dialog does not clip it. It goes
 * back to the page when the dialogs close. Call it when a toast is shown.
 */
export declare function keepToastsOnTop(): void;
/**
 * Tab goes from the last thing in the overlay to the first, and Shift+Tab back. A
 * browser would otherwise take the focus out to its own buttons, or to nothing.
 * Gives back a function that undoes it.
 */
export declare function trapFocus(overlay: HTMLElement): () => void;
/**
 * Escape no longer closes the dialog: the person has to choose one of its actions,
 * as before something is deleted. Gives back a function that undoes it.
 */
export declare function requireChoice(dialog: HTMLDialogElement): () => void;
/**
 * Below the width at which the Ink Frame turns into its phone layout, an overlay that
 * is beside its button on a wider screen comes up from the bottom as a sheet instead.
 */
export declare const narrowScreen = "(width < 768px)";
/**
 * Opens a dialog that is a popover beside `trigger` on a wide screen as a bottom
 * sheet: over the page, with the focus held in it, as openModal() does. The trigger
 * says it is open until it closes, and a tap on the page around it closes it, as a
 * click outside closes the popover.
 */
export declare function openSheet(dialog: HTMLDialogElement, trigger: HTMLElement): void;
