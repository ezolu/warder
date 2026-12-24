/** Long enough to read a sentence or two, twice. */
export declare const toastLasts = 6000;
/**
 * Shows a toast in the page's toaster, which is made if the page has none.
 * Returns what dismisses it.
 */
export declare function showToast(toast: HTMLElement): () => void;
/**
 * Has a toast that is on the page said, timed and dismissed. The dismissal is the
 * caller's, so that React can take the toast away itself. Returns what dismisses it,
 * and what only stops watching it.
 */
export declare function keepToast(toast: HTMLElement, remove: () => void): {
    dismiss: () => void;
    stop: () => void;
};
/**
 * The page's toaster, which is made if the page has none. It is the script's own, so
 * that it can go into a dialog that opens, and React puts its toasts in it.
 */
export declare function toasterOf(page: Document, label?: string): HTMLElement;
