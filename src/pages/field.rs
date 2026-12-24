use askama::{Template, filters::HtmlSafe};

/// One labelled field of a form, with its help or with what is wrong with it.
///
/// A page makes a list of them and its template draws each with `{{ field }}`.
#[derive(Template)]
#[template(path = "partials/field.html")]
pub struct Field<'a> {
    label: &'a str,
    name: &'a str,
    /// The same as the name, unless the page has two fields with that.
    id: &'a str,
    kind: &'a str,
    /// What the browser may fill in, as HTML calls it.
    autocomplete: &'a str,
    value: &'a str,
    /// In characters.
    shortest: Option<usize>,
    longest: Option<usize>,
    /// What an empty field shows, if it may be left empty.
    when_empty: Option<&'a str>,
    /// Values to choose from. Any other can be typed.
    offers: &'a [String],
    is_number: bool,
    is_fixed: bool,
    help: &'a str,
    problem: Option<&'a str>,
    has_focus: bool,
    is_comfortable: bool,
}

impl HtmlSafe for Field<'_> {}

impl<'a> Field<'a> {
    pub fn new(label: &'a str, name: &'a str, kind: &'a str, autocomplete: &'a str) -> Self {
        Self {
            label,
            name,
            id: name,
            kind,
            autocomplete,
            value: "",
            shortest: None,
            longest: None,
            when_empty: None,
            offers: &[],
            is_number: false,
            is_fixed: false,
            help: "",
            problem: None,
            has_focus: false,
            is_comfortable: false,
        }
    }

    pub fn id(self, id: &'a str) -> Self {
        Self { id, ..self }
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

    /// Lets it be left empty, which means what `shown` says.
    pub fn optional(self, shown: &'a str) -> Self {
        let when_empty = Some(shown);
        Self { when_empty, ..self }
    }

    /// Offers these values, and still takes any other.
    pub fn offers(self, offers: &'a [String]) -> Self {
        Self { offers, ..self }
    }

    /// Asks a phone for the keys with digits.
    pub fn number(self) -> Self {
        let is_number = true;
        Self { is_number, ..self }
    }

    /// Shows a value that cannot be changed, so that the browser saves the password with it.
    pub fn fixed(self) -> Self {
        let is_fixed = true;
        Self { is_fixed, ..self }
    }

    /// Puts the cursor there. Only for a page that has nothing else to do.
    pub fn focused(self) -> Self {
        let has_focus = true;
        Self { has_focus, ..self }
    }

    pub fn help(self, help: &'a str) -> Self {
        Self { help, ..self }
    }

    pub fn problem(self, problem: Option<&'a str>) -> Self {
        Self { problem, ..self }
    }
}

/// The fields of a page to sign in, where the form is all there is: as tall as its buttons, with the cursor in the first
/// that has a problem.
pub fn of_sign_in<'a, F: AsMut<[Field<'a>]>>(mut fields: F) -> F {
    for field in fields.as_mut() {
        field.is_comfortable = true;
    }
    focus_on_problem(fields)
}

/// Puts the cursor into the first field that has a problem.
pub fn focus_on_problem<'a, F: AsMut<[Field<'a>]>>(mut fields: F) -> F {
    let mut all = fields.as_mut().iter_mut();
    if let Some(field) = all.find(|field| field.problem.is_some()) {
        field.has_focus = true;
    }
    fields
}
