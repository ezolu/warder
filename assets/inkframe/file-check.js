// Whether a chosen file is one that a file upload takes, in HTML and in React alike.
// A browser's chooser only suggests the files of its accept attribute: a person can
// still choose any other.
/** Whether a file keeps to the rules of its upload. */
export function allowed(file, { accept = "", maxSize }) {
    if (maxSize !== undefined && file.size > maxSize)
        return false;
    const kinds = accept
        .split(",")
        .map((kind) => kind.trim().toLowerCase())
        .filter(Boolean);
    if (kinds.length === 0)
        return true;
    const name = file.name.toLowerCase();
    const type = file.type.toLowerCase();
    return kinds.some((kind) => kind.startsWith(".")
        ? name.endsWith(kind)
        : kind.endsWith("/*")
            ? type.startsWith(kind.slice(0, -1))
            : type === kind);
}
