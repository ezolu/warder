/** A day of the calendar. The month counts from 1. */
export interface Day {
    year: number;
    month: number;
    day: number;
}
/** What is wrong with a day that is a date, as a field's script names the reason. */
export type DayProblem = "rangeUnderflow" | "rangeOverflow" | "unavailable";
export interface Limits {
    min?: Day | null;
    max?: Day | null;
    /** Days in the submitted form, 2026-12-25. */
    unavailable?: readonly string[];
}
/** As a form sends it: 2026-12-05. */
export declare function fromIso(text: string): Day | null;
export declare function toIso({ year, month, day }: Day): string;
export declare const sameDay: (a: Day | null | undefined, b: Day | null | undefined) => boolean;
export declare function compare(a: Day, b: Day): number;
export declare function addDays(date: Day, days: number): Day;
/** On the same day of the month, or on its last where it is shorter. */
export declare function addMonths({ year, month, day }: Day, months: number): Day;
/** From 1 for Monday to 7 for Sunday. */
export declare function weekday(date: Day): number;
export declare function today(): Day;
/** The first day of the week where the language is spoken, from 1 for Monday to 7 for Sunday. */
export declare function firstDayOfWeek(locale: string): number;
/** The weeks of a month, each from the first day of the week. Days of other months are null. */
export declare function monthWeeks(year: number, month: number, firstDay: number): (Day | null)[][];
/** As a person of that language would type it: 05/12/2026, or 12/05/2026 in American English. */
export declare function formatDay(date: Day, locale: string): string;
/** Read as a person typed it, in the order of their language, with its digits or Latin ones. */
export declare function parseDay(text: string, locale: string): Day | null;
/** December 2026, in the language. */
export declare function monthTitle(year: number, month: number, locale: string): string;
/** Saturday 5 December 2026, in the language, as a screen reader says a day. */
export declare function dayName(date: Day, locale: string): string;
/** The day of the month in the language's digits. */
export declare function dayNumber(date: Day, locale: string): string;
/** The days of the week from its first, short and in full. */
export declare function weekdayNames(locale: string, firstDay: number): {
    short: string;
    long: string;
}[];
export declare function problemWith(date: Day, { min, max, unavailable }: Limits): DayProblem | null;
/**
 * Where a key of the calendar moves its focus, as the grid pattern of WAI-ARIA has it:
 * the arrows by a day or a week, Home and End to the ends of the week, Page Up and Page
 * Down by a month, and with Shift by a year. Null for any other key.
 */
export declare function moveFocus(date: Day, key: string, { shift, rtl, firstDay }: {
    shift: boolean;
    rtl: boolean;
    firstDay: number;
}): Day | null;
