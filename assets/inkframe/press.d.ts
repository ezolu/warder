/** Whether a press has begun whose click may still come. */
export declare function isPressing(): boolean;
/**
 * Does what would move the page: now, or once the press that is going on has had
 * its click. What is returned calls it off.
 */
export declare function afterPress(then: () => void): () => void;
