/** What a file upload allows. Left out, anything is. */
export interface FileRules {
    /** As the input's accept attribute has it: ".pdf, image/*". */
    accept?: string;
    /** The largest file, in bytes. */
    maxSize?: number;
}
/** Whether a file keeps to the rules of its upload. */
export declare function allowed(file: Pick<File, "name" | "type" | "size">, { accept, maxSize }: FileRules): boolean;
