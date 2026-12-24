/** Long enough to see that it worked. */
export declare const copiedShows = 2000;
/** Copies the value, shows and says whether it worked, and returns whether it did. */
export declare function copyValue(button: HTMLElement, value: string, copiedLabel?: string, failedLabel?: string): Promise<boolean>;
/** What a button copies, as HTML says it. */
export declare function valueOf(button: HTMLElement): string;
