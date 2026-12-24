/** The red, green and blue of #rrggbb as amounts of light, from 0 to 1, which can be added up. */
export declare function toLight(colour: string): [red: number, green: number, blue: number];
/** The other way. An amount that no screen has becomes the nearest that it has. */
export declare function fromLight(light: [red: number, green: number, blue: number]): string;
