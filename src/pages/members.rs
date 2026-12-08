//! The Members of the Organisation, whom every Member sees, and its open Invitations, which Owners and Admins see and
//! make. What the link of one leads to is in `joining.rs`.

use std::time::Duration;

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
    frames::{self, Section},
    organisation::{Tab, Tabs},
    projects::InvitationId,
    redirect,
    visit::Visit,
};
use crate::{
    links::{Link, Links},
    mailer::{Email, Mailer},
    people::{Delivery, Invitation, InviteError, Invited, Member, Offer, People, Role, Token, Way},
};

/// The address of the page.
pub const PAGE: &str = "/members";

/// How long whoever invites someone waits to see whether the mail server takes the email. Most answer sooner. After
/// that, the list says it.
const TIME_TO_SEE: Duration = Duration::from_secs(3);

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct Asked {
    /// The Invitation that was just sent.
    invited: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct Fields {
    email: String,
    role: String,
}

#[derive(Template)]
#[template(path = "organisation/members.html")]
struct Members<'a> {
    visit: &'a Visit,
    member: &'a Member,
    tabs: Tabs<'a>,
    members: Vec<Member>,
    by_email: bool,
    /// For those who may invite.
    inviting: Option<Inviting<'a>>,
    /// The address that was just invited, and the link to pass on.
    new_link: Option<(&'a str, &'a str)>,
    just_sent: Option<i64>,
}

struct Inviting<'a> {
    open: Vec<Invitation>,
    email: &'a str,
    role: Role,
    problem: Option<&'static str>,
}

/// What the page shows beside the lists.
enum News<'a> {
    None,
    /// An Invitation that was not made.
    Refused(&'a str, Role, &'static str),
    NewLink(&'a str, &'a str),
    /// The Invitation with this id, whatever has become of its email.
    JustSent(i64),
}

impl Role {
    /// What a Member with it may do.
    pub(super) fn explained(self) -> &'static str {
        match self {
            Self::Owner => {
                "Does everything, including deleting Projects, making other Owners and changing the \
                Organisation’s settings."
            }
            Self::Admin => {
                "Runs Projects, Channels, Alert rules and Cron Monitors, and manages Members below \
                Owner."
            }
            Self::Contributor => "Resolves, mutes and labels Issues, and saves searches.",
            Self::Viewer => {
                "Reads everything, and changes only their own notification preferences."
            }
        }
    }

    /// In a sentence: "a Viewer".
    pub(super) fn with_article(self) -> String {
        let article = match self {
            Self::Owner | Self::Admin => "an",
            Self::Contributor | Self::Viewer => "a",
        };
        format!("{article} {}", self.name())
    }
}

impl Member {
    fn invites(&self) -> bool {
        self.role >= Role::Admin
    }
}

/// What the template uses.
impl Inviting<'_> {
    fn fields(&self) -> [Field<'_>; 1] {
        focus_on_problem([Field::new("Email", "email", "email", "off")
            .value(self.email)
            .problem(self.problem)])
    }
}

impl Members<'_> {
    fn to(&self, address: &str) -> Link {
        let links = &self.visit.links;
        links.in_organisation(&self.member.organisation, address)
    }

    fn change(&self, invitation: &Invitation, action: &str) -> Link {
        self.to(&format!("{PAGE}/invitations/{}/{action}", invitation.id))
    }

    fn may_change(&self, invitation: &Invitation) -> bool {
        self.member.role.may_invite(invitation.role)
    }

    /// The Roles that the Member may give.
    fn roles(&self) -> impl Iterator<Item = &'static Role> {
        let own = self.member.role;
        Role::ALL.iter().filter(move |role| own.may_invite(**role))
    }

    /// The Invitation that was just sent, if it is still open.
    fn news(&self) -> Option<&Invitation> {
        let mut open = self.inviting.as_ref()?.open.iter();
        open.find(|invitation| Some(invitation.id) == self.just_sent)
    }
}

pub async fn page(
    State(app): State<App>,
    visit: Visit,
    member: Member,
    Query(asked): Query<Asked>,
) -> Result<Response, Failure> {
    let just_sent = asked.invited.and_then(|id| id.parse().ok());
    let news = just_sent.map_or(News::None, News::JustSent);
    draw(&app, &visit, &member, news).await
}

pub async fn invite(
    State(app): State<App>,
    visit: Visit,
    member: Member,
    Form(Fields { email, role }): Form<Fields>,
) -> Result<Response, Failure> {
    // The page offers nothing else.
    let role = Role::parse(&role).ok_or(Failure::NotFound)?;
    match app.people.invite(&member, &email, role, way(&app)).await {
        Ok(invited) => deliver(&app, &visit, &member, invited).await,
        Err(InviteError::Problem(problem)) => {
            let news = News::Refused(&email, role, problem);
            let page = draw(&app, &visit, &member, news).await?;
            Ok((StatusCode::UNPROCESSABLE_ENTITY, page).into_response())
        }
        Err(error) => Err(error.into()),
    }
}

pub async fn resend(
    State(app): State<App>,
    visit: Visit,
    member: Member,
    InvitationId(invitation): InvitationId,
) -> Result<Response, Failure> {
    let inviting = app.people.invite_again(&member, invitation, way(&app));
    deliver(&app, &visit, &member, inviting.await?).await
}

pub async fn revoke(
    State(app): State<App>,
    member: Member,
    InvitationId(invitation): InvitationId,
) -> Result<Response, Failure> {
    match app.people.revoke_invitation(&member, invitation).await {
        // The list shows what is left, and who has joined.
        Ok(()) | Err(InviteError::Gone) => {}
        Err(error) => return Err(error.into()),
    }
    Ok(redirect(
        &app.links.in_organisation(&member.organisation, PAGE),
    ))
}

impl From<InviteError> for Failure {
    fn from(error: InviteError) -> Self {
        match error {
            InviteError::Forbidden => Self::Forbidden,
            InviteError::Problem(_) | InviteError::Gone => Self::NotFound,
            InviteError::Storage(error) => error.into(),
        }
    }
}

fn way(app: &App) -> Way {
    match app.mailer {
        Some(_) => Way::ByEmail,
        None => Way::ByHand,
    }
}

/// Emails the new link, or shows it if Warder cannot send email. It never does both (ADR 0010).
async fn deliver(
    app: &App,
    visit: &Visit,
    member: &Member,
    invited: Invited,
) -> Result<Response, Failure> {
    let link = app.links.with_origin(&app.links.join(&invited.token));
    let Some(mailer) = &app.mailer else {
        let news = News::NewLink(&invited.email, &link);
        return draw(app, visit, member, news).await;
    };
    let address = format!("{PAGE}?invited={}", invited.id);
    let settled = send(app, mailer, invited, link);
    tokio::select! {
        () = settled => {}
        () = app.clock.sleep_until(app.clock.now() + TIME_TO_SEE) => {}
    }
    Ok(redirect(
        &app.links.in_organisation(&member.organisation, &address),
    ))
}

/// Has the Invitation emailed. What it returns waits until that has worked or failed.
fn send(
    app: &App,
    mailer: &Mailer,
    invited: Invited,
    link: String,
) -> impl Future<Output = ()> + Send + use<> {
    let Invited {
        token, being_sent, ..
    } = invited;
    let Some(mut being_sent) = being_sent else {
        unreachable!("it was made to be sent by email");
    };
    let settled = being_sent.settled();
    let people = app.people.clone();
    let writing = write_invitation(people.clone(), app.links.clone(), token, link);
    // Dropped without running if the email is not sent, and `being_sent` with it.
    let sent = async move { people.invitation_was_sent(being_sent).await };
    mailer.send_then(writing, sent);
    settled
}

/// The email with the link, unless the Invitation was revoked or got another link while this one waited.
async fn write_invitation(
    people: People,
    links: Links,
    token: Token,
    link: String,
) -> Option<Email> {
    let offer = match people.offer(&token).await {
        Ok(offer) => offer?,
        Err(error) => {
            tracing::error!(%error, "an Invitation could not be read, so it was not sent");
            return None;
        }
    };
    let Offer {
        organisation,
        inviter,
        email: to,
        ..
    } = offer;
    let warder = links.with_origin(&links.of_installation("/"));
    let role = offer.role.with_article();
    let text = format!(
        "{inviter} invited you to join {organisation} as {role}, on Warder at {warder}\n\n\
        Open this link within 7 days to choose your name and password. It works once.\n\n\
        {link}\n\n\
        If you did not expect this, ignore this email.\n"
    );
    let subject = format!("Join {organisation} on Warder");
    Some(Email { to, subject, text })
}

async fn draw(
    app: &App,
    visit: &Visit,
    member: &Member,
    news: News<'_>,
) -> Result<Response, Failure> {
    let (mut new_link, mut just_sent) = (None, None);
    let (mut email, mut role, mut problem) = ("", Role::Contributor, None);
    match news {
        News::None => {}
        News::Refused(typed, chosen, why) => (email, role, problem) = (typed, chosen, Some(why)),
        News::NewLink(email, link) => new_link = Some((email, link)),
        News::JustSent(id) => just_sent = Some(id),
    }
    let inviting = if member.invites() {
        Some(Inviting {
            open: app.people.open_invitations(&member.organisation).await?,
            email,
            role,
            problem,
        })
    } else {
        None
    };
    let middle = Members {
        visit,
        member,
        tabs: Tabs {
            visit,
            member,
            open: Tab::Members,
        },
        members: app.people.members(&member.organisation).await?,
        by_email: app.mailer.is_some(),
        inviting,
        new_link,
        just_sent,
    };
    let section = Some(Section::Organisation);
    frames::signed_in(visit, member, section, "Members", &middle)
}
