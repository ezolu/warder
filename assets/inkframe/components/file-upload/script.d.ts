import { type FileState } from "../../file-upload.ts";
export type { FileState };
/** What an "ink-upload" event carries. */
export interface UploadDetail {
    name: string;
    /** What was chosen. A file the page listed from before has none. */
    file?: File;
    /** How much is done, out of 100, once the total is known. */
    progress: (value: number) => void;
    complete: () => void;
    /** With why, in the page's language. Left out, the upload's own words. */
    fail: (message?: string) => void;
}
