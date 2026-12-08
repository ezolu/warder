use askama::{Template, filters::HtmlSafe};

/// One labelled field of a form, with its help or with what is wrong with it.
///
/// A page makes a list of them and its template draws each with `{{ field }}`.
#[derive(Template)]
#[template(path = "partials/field.html")]
pub struct Field<'a> {
    label: &'a str,
    name: &'a str,
    kind: &'a str,
    /// What the browser may fill in, as HTML calls it.
    autocomplete: &'a str,
    value: &'a str,
    /// In characters.
    shortest: Option<usize>,
    longest: Option<usize>,
    help: &'a str,
    problem: Option<&'a str>,
    has_focus: bool,
}

impl HtmlSafe for Field<'_> {}

impl<'a> Field<'a> {
    pub fn new(label: &'a str, name: &'a str, kind: &'a str, autocomplete: &'a str) -> Self {
        Self {
            label,
            name,
            kind,
            autocomplete,
            value: "",
            shortest: None,
            longest: None,
            help: "",
            problem: None,
            has_focus: false,
        }
    }

    /// Never for a password.
    pub fn value(self, value: &'a str) -> Self {
        Self { value, ..self }
    }

    pub fn shortest(self, characters: usize) -> Self {
        let shortest = Some(characters);
        Self { shortest, ..self }
    }

    pub fn longest(self, characters: usize) -> Self {
        let longest = Some(characters);
        Self { longest, ..self }
    }

    pub fn help(self, help: &'a str) -> Self {
        Self { help, ..self }
    }

    pub fn problem(self, problem: Option<&'a str>) -> Self {
        Self { problem, ..self }
    }
}

/// Puts the cursor into the first field that has a problem.
pub fn focus_on_problem<const N: usize>(mut fields: [Field<'_>; N]) -> [Field<'_>; N] {
    if let Some(field) = fields.iter_mut().find(|field| field.problem.is_some()) {
        field.has_focus = true;
    }
    fields
}
