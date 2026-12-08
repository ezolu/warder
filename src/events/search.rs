//! The language in which people search Issues.
//!
//! ```text
//! search = (text | key ":" value)*
//! ```
//!
//! They are separated by spaces, and all of them have to be true of one Event. Text, keys and values can be in
//! quotes, in which `\"` is a quote and `\\` a backslash. A backslash in front of anything else is one too.

/// How long a search can be, in bytes.
const LONGEST: usize = 1024;

const MOST_TAGS: usize = 8;
const MOST_TEXTS: usize = 16;

/// What one Event of an Issue must have.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Search {
    /// Keys with their values, exactly as they are.
    pub tags: Vec<(String, String)>,
    /// In each of them, the words follow one another. Case and accents do not matter.
    pub texts: Vec<String>,
}

/// What is wrong with a search, in words for the person who typed it.
#[derive(Clone, Debug, PartialEq)]
pub struct Mistake(pub String);

fn mistake<T>(text: impl Into<String>) -> Result<T, Mistake> {
    Err(Mistake(text.into()))
}

impl Search {
    pub fn parse(text: &str) -> Result<Self, Mistake> {
        if text.len() > LONGEST {
            return mistake("This search is too long. It can have up to 1,024 bytes.");
        }
        let mut search = Self::default();
        let mut rest = text.trim_start();
        while !rest.is_empty() {
            let typed = take(&mut rest, |it| it.is_whitespace() || it == ':')?;
            if let Some(after) = rest.strip_prefix(':') {
                rest = after;
                if typed.is_empty() {
                    return mistake(
                        "There is nothing before “:”. Put the key of a Tag there, as in region:eu, or put \
                        text with “:” in quotes.",
                    );
                }
                let value = take(&mut rest, char::is_whitespace)?;
                if value.is_empty() {
                    return mistake(format!(
                        "There is no value after “{typed}:”. To search for text with “:” in it, put it in \
                        quotes, as in \"{typed}: …\"."
                    ));
                }
                search.tags.push((typed, value));
            } else if typed.contains(char::is_alphanumeric) {
                search.texts.push(typed);
            } else {
                return mistake(format!(
                    "“{typed}” has no letter or digit. Only words can be searched for."
                ));
            }
            rest = rest.trim_start();
        }
        if search.tags.len() > MOST_TAGS {
            return mistake("This search has too many Tags. It can have up to 8.");
        }
        if search.texts.len() > MOST_TEXTS {
            return mistake(
                "This search has too many words. It can have up to 16, and those in quotes count as one.",
            );
        }
        Ok(search)
    }

    /// What to type to find the Issues with an Event that has this Tag, or `None` if that cannot be asked for.
    pub fn for_tag(key: &str, value: &str) -> Option<String> {
        let typed = format!("{}:{}", written(key), written(value));
        let wanted = Self::default().with_tag(key, value);
        (Self::parse(&typed).ok()? == wanted).then_some(typed)
    }

    /// The same, and the Event has this Tag too.
    pub fn with_tag(mut self, key: &str, value: &str) -> Self {
        self.tags.push((key.to_owned(), value.to_owned()));
        self
    }

    /// Whether it finds every Issue.
    pub fn is_empty(&self) -> bool {
        self.tags.is_empty() && self.texts.is_empty()
    }
}

/// A key or a value as it has to be typed, in quotes only if it needs them.
fn written(text: &str) -> String {
    let is_plain = |it: char| !it.is_whitespace() && !matches!(it, ':' | '"' | '\\');
    if text.chars().all(is_plain) {
        return text.to_owned();
    }
    format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""))
}

/// Takes what is at the start of `rest`, up to a character that `ends` it outside of quotes.
fn take(rest: &mut &str, ends: impl Fn(char) -> bool) -> Result<String, Mistake> {
    let mut taken = String::new();
    let mut characters = rest.char_indices();
    let mut is_quoted = false;
    while let Some((at, character)) = characters.next() {
        match character {
            '"' => is_quoted = !is_quoted,
            // In front of anything else, it is only a backslash.
            '\\' if is_quoted && rest[at + 1..].starts_with(['"', '\\']) => {
                taken.extend(characters.next().map(|(_, escaped)| escaped));
            }
            _ if !is_quoted && ends(character) => {
                *rest = &rest[at..];
                return Ok(taken);
            }
            _ => taken.push(character),
        }
    }
    if is_quoted {
        return mistake(
            "A “\"” is missing. Text in quotes has one at its start and one at its end.",
        );
    }
    *rest = "";
    Ok(taken)
}
