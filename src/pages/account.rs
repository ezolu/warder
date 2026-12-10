//! The Account of whoever is signed in: their name, password, 2FA and email address, and their place in each Organisation,
//! which they can leave. How the address changes is in `address.rs`.
//!
//! Everything about the User alone has an address outside any Organisation. Their Notification emails and leaving are
//! about one Organisation, so where there are many, those forms are sent to its addresses.

use askama::Template;
use axum::{
    Form,
    extract::{Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde::Deserialize;

use super::{
    App, date,
    failure::Failure,
    field::{Field, focus_on_problem},
    frames,
    members::PAGE as MEMBERS,
    redirect, sign_in,
    two_factor::{self, PAGE as SET_UP_2FA},
    visit::{Visit, end_session, start_session},
};
use crate::{
    links::{Link, Links},
    notifications::EmailsMember,
    people::{
        AccountError, AwaitedChange, Delivery, LONGEST_NAME, LeaveError, Member, RECOVERY_CODES,
        SHORTEST_PASSWORD, TwoFactor, Typed, Unproved, User,
    },
};

/// The address of the page.
pub const PAGE: &str = "/account";

/// Where the form to leave is sent to. It is about the Organisation, and not about the User alone.
pub const LEAVE: &str = "/members/leave";

/// Where the form with the name is sent to.
pub const NAME: &str = "/account/name";

/// Where the form with the password is sent to.
pub const PASSWORD: &str = "/account/password";

/// Where the form to make new recovery codes is sent to.
pub const NEW_CODES: &str = "/account/2fa/codes";

/// Where the form to turn off 2FA is sent to.
pub const TURN_OFF_2FA: &str = "/account/2fa/off";

/// Where the form with the email address is sent to.
pub const EMAIL: &str = "/account/email";

/// Where the choice about Notification emails is sent to.
pub const NOTIFICATIONS: &str = "/account/notifications";

impl Unproved {
    /// What to say beside the field.
    pub(super) fn explained(self) -> &'static str {
        match self {
            Self::WrongPassword => "This password is wrong.",
            Self::WrongCode => "This code is wrong.",
            Self::UsedCode => "This code was used already. Wait until your app shows the next one.",
            Self::TooManyCodes => {
                "There were too many wrong codes. Wait for up to an hour, or use a recovery code."
            }
        }
    }
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct Asked {
    /// What was just changed, such as `name`.
    changed: String,
    /// In which Organisation, by its id in addresses, where there are many.
    organisation: String,
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct NewName {
    name: String,
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct NewPassword {
    current_password: String,
    new_password: String,
    code: String,
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct Choice {
    /// `on` if the box is ticked.
    emails: String,
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct Proof {
    password: String,
    code: String,
}

/// The forms of the page that ask for proof that it is the User.
#[derive(Clone, Copy, PartialEq)]
pub enum Asking {
    Address,
    Password,
    NewCodes,
    TurningOff,
    /// Leaving the Organisation of the Member with this id.
    Leaving(i64),
}

/// What the page shows beside what is stored: what was just done, or why it was not.
#[derive(Default)]
pub struct News<'a> {
    pub changed: &'a str,
    /// The Organisation that `changed` is about, by its id in addresses, where there are many.
    pub organisation: &'a str,
    /// The name that was typed, and what is wrong with it.
    pub name: Option<(&'a str, &'static str)>,
    pub new_password: Option<&'static str>,
    /// The email address that was typed, if nothing came of it.
    pub email: Option<&'a str>,
    pub email_problem: Option<&'static str>,
    /// What was wrong with the password or the code, and in which form.
    pub unproved: Option<(Asking, Unproved)>,
    /// The Member who could not leave, because they are the only Owner.
    pub only_owner: Option<i64>,
}

/// The User's place in one Organisation, as the page shows it.
struct Place {
    member: Member,
    is_last_owner: bool,
    /// Whether they get the Organisation's Notifications by email.
    wants_emails: bool,
    /// The Channels that email them.
    emailing: Vec<EmailsMember>,
    /// The ids of the fields to leave, which differ for each.
    leave_ids: (String, String),
}

#[derive(Template)]
#[template(path = "account.html")]
struct Account<'a> {
    visit: &'a Visit,
    user: &'a User,
    /// Each of the User's places, in the order in which they joined. Where there is one Organisation, there is one.
    places: Vec<Place>,
    can_email: bool,
    awaited: Option<AwaitedChange>,
    two_factor: Option<TwoFactor>,
    news: News<'a>,
}

/// What the template uses.
impl Account<'_> {
    /// Whether the installation holds many Organisations. Then the page is outside any of them, and lists each.
    fn holds_many(&self) -> bool {
        self.visit.links.holds_many()
    }

    /// The place in the one Organisation, where there is one.
    fn place(&self) -> Option<&Place> {
        self.places.first().filter(|_| !self.holds_many())
    }

    /// The place in which the Notification emails were just turned on or off, as `changed` says, if they are so now.
    fn emails_changed(&self, changed: &str, wanted: bool) -> Option<&Place> {
        if self.news.changed != changed {
            return None;
        }
        let mut places = self.places.iter();
        let place = match self.holds_many() {
            true => places.find(|it| it.member.organisation.public_id == self.news.organisation),
            false => places.next(),
        };
        place.filter(|it| it.wants_emails == wanted)
    }

    /// The place in the one Organisation, where there is one, if it requires 2FA.
    fn requiring_2fa(&self) -> Option<&Place> {
        self.place()
            .filter(|it| it.member.organisation.requires_2fa)
    }

    /// Whether one of the User's Organisations requires 2FA.
    fn is_2fa_required(&self) -> bool {
        self.places
            .iter()
            .any(|it| it.member.organisation.requires_2fa)
    }

    /// The Channels that email them, as in "On call (Shop), Nightly (Jobs)".
    fn emailing_them(&self, place: &Place) -> String {
        let all = place.emailing.iter();
        let named = all.map(|it| format!("{} ({})", it.channel_name, it.project_name));
        named.collect::<Vec<_>>().join(", ")
    }

    fn name(&self) -> [Field<'_>; 1] {
        let (value, problem) = match self.news.name {
            Some((typed, problem)) => (typed, Some(problem)),
            None => (self.user.name.as_str(), None),
        };
        focus_on_problem([Field::new("Your name", "name", "text", "name")
            .value(value)
            .longest(LONGEST_NAME)
            .problem(problem)])
    }

    fn passwords(&self) -> Vec<Field<'_>> {
        let new = Field::new("New password", "new_password", "password", "new-password")
            .shortest(SHORTEST_PASSWORD)
            .help("At least 12 characters.")
            .problem(self.news.new_password);
        let mut fields = self.proof(Asking::Password);
        fields.insert(1, new);
        focus_on_problem(fields)
    }

    fn address(&self) -> Vec<Field<'_>> {
        let new = Field::new("New email address", "email", "email", "email")
            .value(self.news.email.unwrap_or_default())
            .problem(self.news.email_problem);
        let mut fields = self.proof(Asking::Address);
        fields.insert(0, new);
        focus_on_problem(fields)
    }

    /// The fields that prove that it is the User: the password, and then a code if they use 2FA.
    fn proof(&self, form: Asking) -> Vec<Field<'_>> {
        let (password_id, code_id) = match form {
            Asking::Address => ("password-to-move", "code-to-move"),
            Asking::Password => ("current_password", "code-for-password"),
            Asking::NewCodes => ("password-for-codes", "code-for-codes"),
            Asking::TurningOff => ("password-to-turn-off", "code-to-turn-off"),
            Asking::Leaving(member) => {
                let mut places = self.places.iter();
                let place = places.find(|it| it.member.id == member);
                let (password, code) = &place.expect("a place of the User's").leave_ids;
                (password.as_str(), code.as_str())
            }
        };
        let (label, name) = match form {
            Asking::Password => ("Current password", "current_password"),
            _ => ("Your password", "password"),
        };
        let why = self.news.unproved.filter(|(refused, _)| *refused == form);
        let why = why.map(|(_, why)| why);
        let (wrong_password, wrong_code) = match why {
            Some(Unproved::WrongPassword) => (why, None),
            _ => (None, why),
        };
        let password = Field::new(label, name, "password", "current-password")
            .id(password_id)
            .problem(wrong_password.map(Unproved::explained));
        let code = Field::new("2FA code", "code", "text", "one-time-code")
            .id(code_id)
            .help("From your app, or a recovery code.")
            .problem(wrong_code.map(Unproved::explained));
        let code = self.two_factor.is_some().then_some(code);
        focus_on_problem([password].into_iter().chain(code).collect())
    }

    /// The fields to leave the Organisation of `place`.
    fn leaving(&self, place: &Place) -> Vec<Field<'_>> {
        self.proof(Asking::Leaving(place.member.id))
    }

    /// Whether `form` was sent and refused, so that it has to be open.
    fn is_refused(&self, form: Asking) -> bool {
        self.news
            .unproved
            .is_some_and(|(refused, _)| refused == form)
    }

    /// Whether the form to leave the Organisation of `place` has to be open.
    fn is_leaving(&self, place: &Place) -> bool {
        self.is_refused(Asking::Leaving(place.member.id))
            || self.news.only_owner == Some(place.member.id)
    }
}

pub async fn page(
    State(app): State<App>,
    visit: Visit,
    user: User,
    Query(asked): Query<Asked>,
) -> Result<Response, Failure> {
    let news = News {
        changed: &asked.changed,
        organisation: &asked.organisation,
        ..News::default()
    };
    draw(&app, &visit, &user, news).await
}

pub async fn rename(
    State(app): State<App>,
    visit: Visit,
    user: User,
    Form(NewName { name }): Form<NewName>,
) -> Result<Response, Failure> {
    let problem = match app.people.rename(&user, &name).await {
        Ok(()) => return Ok(redirect(&after(&app.links, "name"))),
        Err(AccountError::Problem(problem)) => problem,
        Err(error) => return otherwise(&app, error),
    };
    let news = News {
        name: Some((&name, problem)),
        ..News::default()
    };
    refuse(&app, &visit, &user, news).await
}

/// Whether the Member gets the Notifications of their Organisation by email. It is about that Organisation, so its address
/// is the Organisation's.
pub async fn choose_emails(
    State(app): State<App>,
    member: Member,
    Form(Choice { emails }): Form<Choice>,
) -> Result<Response, Failure> {
    let wanted = emails == "on";
    match app.people.choose_notification_emails(&member, wanted).await {
        Ok(()) => {
            let what = if wanted { "emails-on" } else { "emails-off" };
            Ok(redirect(&after_in(&app.links, what, &member)))
        }
        Err(error) => otherwise(&app, error),
    }
}

pub async fn change_password(
    State(app): State<App>,
    visit: Visit,
    user: User,
    Form(typed): Form<NewPassword>,
) -> Result<Response, Failure> {
    let current = Typed {
        password: typed.current_password,
        code: typed.code,
    };
    let new = typed.new_password;
    let people = &app.people;
    let changing = people.change_password(&user, current, new, &visit.token);
    let mut news = News::default();
    match changing.await {
        Ok(token) => {
            let mut response = redirect(&after(&app.links, "password"));
            start_session(&app.links, &mut response, &token);
            return Ok(response);
        }
        Err(AccountError::Problem(problem)) => news.new_password = Some(problem),
        Err(AccountError::Unproved(why)) => news.unproved = Some((Asking::Password, why)),
        Err(error) => return otherwise(&app, error),
    }
    refuse(&app, &visit, &user, news).await
}

/// Leaving an Organisation. It is about that Organisation, so its address is the Organisation's. Where there is one, the
/// User goes with it; where there are many, the User stays, signed in, and the Account says that they left.
pub async fn leave(
    State(app): State<App>,
    visit: Visit,
    member: Member,
    Form(Proof { password, code }): Form<Proof>,
) -> Result<Response, Failure> {
    let typed = Typed { password, code };
    let user = &member.user;
    match app.people.leave(&member, typed).await {
        // Someone has just removed them, which comes to the same.
        Ok(()) | Err(LeaveError::Gone) if app.links.holds_many() => {
            Ok(redirect(&after(&app.links, "left")))
        }
        Ok(()) | Err(LeaveError::Gone) => {
            let mut response = redirect(&sign_in::after_leaving(&app.links));
            end_session(&app.links, &mut response);
            Ok(response)
        }
        Err(LeaveError::Unproved(why)) => {
            let news = News {
                unproved: Some((Asking::Leaving(member.id), why)),
                ..News::default()
            };
            refuse(&app, &visit, user, news).await
        }
        // The page says it.
        Err(LeaveError::LastOwner) => {
            let news = News {
                only_owner: Some(member.id),
                ..News::default()
            };
            let page = draw(&app, &visit, user, news).await?;
            Ok((StatusCode::CONFLICT, page).into_response())
        }
        Err(LeaveError::Storage(error)) => Err(error.into()),
    }
}

/// Makes new recovery codes, and shows them.
pub async fn renew_codes(
    State(app): State<App>,
    visit: Visit,
    user: User,
    Form(Proof { password, code }): Form<Proof>,
) -> Result<Response, Failure> {
    let typed = Typed { password, code };
    match app.people.renew_recovery_codes(&user, typed).await {
        Ok(Some(codes)) => two_factor::draw_codes(&visit, &codes, PAGE),
        // It was turned off meanwhile. The page says so.
        Ok(None) => Ok(redirect(&app.links.of_installation(PAGE))),
        Err(AccountError::Unproved(why)) => {
            let news = News {
                unproved: Some((Asking::NewCodes, why)),
                ..News::default()
            };
            refuse(&app, &visit, &user, news).await
        }
        Err(error) => otherwise(&app, error),
    }
}

pub async fn turn_off_2fa(
    State(app): State<App>,
    visit: Visit,
    user: User,
    Form(Proof { password, code }): Form<Proof>,
) -> Result<Response, Failure> {
    let typed = Typed { password, code };
    match app.people.turn_off_2fa(&user, typed).await {
        Ok(()) => Ok(redirect(&after(&app.links, "2fa"))),
        Err(AccountError::Unproved(why)) => {
            let news = News {
                unproved: Some((Asking::TurningOff, why)),
                ..News::default()
            };
            refuse(&app, &visit, &user, news).await
        }
        Err(error) => otherwise(&app, error),
    }
}

/// The answer to an error that is about nothing in the form.
pub fn otherwise(app: &App, error: AccountError) -> Result<Response, Failure> {
    match error {
        AccountError::Storage(error) => Err(error.into()),
        // They were signed out with that, so this leads to the page to sign in.
        _ => Ok(redirect(&app.links.of_installation(PAGE))),
    }
}

/// The page, which says that `what` was changed.
pub fn after(links: &Links, what: &str) -> Link {
    links.of_installation(&format!("{PAGE}?changed={what}"))
}

/// The page, which says that `what` was changed about the place of `member`.
fn after_in(links: &Links, what: &str, member: &Member) -> Link {
    match links.holds_many() {
        true => {
            let id = &member.organisation.public_id;
            links.of_installation(&format!("{PAGE}?changed={what}&organisation={id}"))
        }
        false => after(links, what),
    }
}

/// The page, with what is wrong with something that was typed.
pub async fn refuse(
    app: &App,
    visit: &Visit,
    user: &User,
    news: News<'_>,
) -> Result<Response, Failure> {
    let page = draw(app, visit, user, news).await?;
    Ok((StatusCode::UNPROCESSABLE_ENTITY, page).into_response())
}

async fn draw(app: &App, visit: &Visit, user: &User, news: News<'_>) -> Result<Response, Failure> {
    let can_email = app.mailer.is_some();
    let awaited = if can_email {
        app.people.awaited_address_change(user).await?
    } else {
        None
    };
    let memberships = visit.session.as_ref().map(|it| it.memberships.clone());
    let mut places = Vec::new();
    for member in memberships.into_iter().flatten() {
        let emailing = app.channels.emailing_members(&member.organisation).await?;
        let id = &member.organisation.public_id;
        let leave_ids = match app.links.holds_many() {
            true => (
                format!("password-to-leave-{id}"),
                format!("code-to-leave-{id}"),
            ),
            false => ("password-to-leave".to_owned(), "code-to-leave".to_owned()),
        };
        places.push(Place {
            is_last_owner: app.people.is_last_owner(&member).await?,
            wants_emails: app.people.wants_notification_emails(&member).await?,
            emailing: emailing
                .into_iter()
                .filter(|it| it.member == member.id)
                .collect(),
            leave_ids,
            member,
        });
    }
    let middle = Account {
        visit,
        user,
        places,
        can_email,
        awaited,
        two_factor: app.people.two_factor(user).await?,
        news,
    };
    frames::of_user(visit, user, "Account", &middle)
}
