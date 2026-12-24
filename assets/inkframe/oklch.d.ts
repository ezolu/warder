/**
 * A colour by how light it looks (0 to 1), how strong it is, and its hue. The
 * same lightness looks equally light in every hue, which sRGB does not give.
 * The numbers are those of https://bottosson.github.io/posts/oklab/.
 */
export interface Oklch {
    lightness: number;
    chroma: number;
    /** In radians. */
    hue: number;
}
/** From #rrggbb. */
export declare function toOklch(colour: string): Oklch;
/** As #rrggbb. A colour too strong for a screen is made weaker, and keeps its lightness and hue. */
export declare function toHex({ lightness, chroma, hue }: Oklch): string;
