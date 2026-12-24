/** Sets up one dialog. Opening it does so too, for one that came after this script. */
export declare function setUpDialog(dialog: HTMLDialogElement): void;
/** Opens a dialog, and gives the focus back to `trigger` when it closes. */
export declare function openDialog(dialog: HTMLDialogElement, trigger?: Element | null): void;
