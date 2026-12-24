import { type Urgency } from "./announce.ts";
/** Where a file has got: chosen, on its way, there, refused by the rules, or lost on the way. */
export type FileState = "waiting" | "uploading" | "complete" | "rejected" | "failed";
/** Every word of an upload, in the page's language. */
export interface FileWords {
    waiting: string;
    uploading: string;
    complete: string;
    failed: string;
    /** What is allowed, said of a file that is not. */
    rejected: string;
    remove: string;
    retry: string;
}
export declare const fileWords: FileWords;
/** What a file's row says of it. A rejection or a failure may give its own reason. */
export declare function statusOf(state: FileState, words: FileWords, message?: string): string;
/** A file that went wrong breaks in, so that a person can act on it at once. */
export declare function urgencyOf(state: FileState): Urgency;
/** Has a screen reader say what became of a file, as "report.pdf: Uploaded". */
export declare function sayState(name: string, state: FileState, text: string, control: Element): void;
/**
 * The id and name of a file's Remove or Retry: its own words, then the file's name
 * ("Remove report.pdf"), so that a list of them can be told apart. `nameId` is the
 * id of the element that holds the file's name.
 */
export declare function actionLabel(nameId: string, action: "remove" | "retry"): {
    id: string;
    "aria-labelledby": string;
};
/**
 * The files a form sends: those listed that wait for it. One the app has taken on,
 * to upload itself, is not sent again, and neither is one that was rejected.
 */
export declare function toSend<Listed extends {
    file?: File;
    state: FileState;
}>(files: Iterable<Listed>): File[];
/** Has the input hold what a form sends of the list. */
export declare function keepListed(input: HTMLInputElement, files: Iterable<{
    file?: File;
    state: FileState;
}>): void;
