export interface DatePicker {
    /** As it is sent: 2026-12-05, or nothing while there is no date that can be. */
    value(): string;
    /** Sets it from the form it is sent in, or clears it with "". */
    set(value: string): void;
    /** Puts the field back as it was. */
    destroy(): void;
}
/** Makes a date picker of `root`, its .ink-date-picker, which holds its input and its button. */
export declare function enhanceDatePicker(root: HTMLElement): DatePicker | null;
