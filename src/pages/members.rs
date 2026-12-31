//! The Members of the Organisation, whom every Member sees, and its open Invitations, which Owners and Admins see and
//! make. What the link of one leads to is in `joining.rs`.

use std::collections::HashSet;

use askama::Template;
use axum::{
    Form,
    extract::{Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde::Deserialize;

use super::{
    App,
    account::PAGE as ACCOUNT,
    date,
    failure::Failure,
    field::{Field, focus_on_problem},
    frames::{self, Section},
    organisation::{Tab, Tabs},
    projects::{InvitationId, MemberId},
    redirect,
    settings::to_turn_on_email,
    visit::Visit,
    wait_to_see,
};
use crate::{
    links::{Link, Links},
    mailer::{Email, Mailer, Of},
    notifications::EmailsMember,
    people::{
        Delivery, Invitation, InviteError, Invited, ManageError, Member, Offer, People, Role,
        Token, Way,
    },
};

/// The address of the page.
pub const PAGE: &str = "/members";

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct Asked {
    /// The Invitation that was just sent.
    invited: Option<String>,
    /// The Member who just got another Role.
    changed: Option<String>,
    /// The Member who was just removed.
    removed: Option<String>,
    /// The Member whose 2FA was just turned off.
    without_2fa: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct Fields {
    email: String,
    role: String,
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct NewRole {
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
    /// For an Operator, where to turn email on.
    to_turn_on_email: Option<Link>,
    /// For those who may invite.
    inviting: Option<Inviting<'a>>,
    /// The address that was just invited, and the link to pass on.
    new_link: Option<(&'a str, &'a str)>,
    just_sent: Option<i64>,
    just_changed: Option<i64>,
    just_removed: Option<i64>,
    just_without_2fa: Option<i64>,
    /// The only Owner was to be one no longer.
    needs_owner: bool,
    /// The Member whose 2FA was to be turned off, but whose User belongs to another Organisation too.
    kept_2fa: Option<i64>,
    /// The Members whose Users belong to another Organisation too, where there are many, so that nobody here may turn off
    /// their 2FA (ADR 0017).
    elsewhere_too: HashSet<i64>,
    /// Why a new link for an Invitation was not made.
    not_renewed: Option<&'a str>,
    /// The Channels that email a Member, or one who was.
    emailing: Vec<EmailsMember>,
}

struct Inviting<'a> {
    open: Vec<Invitation>,
    email: &'a str,
    role: Role,
    problem: Option<&'a str>,
}

/// What the page shows beside the lists.
enum News<'a> {
    None,
    /// An Invitation that was not made.
    Refused(&'a str, Role, &'a str),
    /// A new link that was not made, and why.
    NotRenewed(&'a str),
    NewLink(&'a str, &'a str),
    /// The Invitation with this id, whatever has become of its email.
    JustSent(i64),
    /// The Member with this id has another Role.
    JustChanged(i64),
    /// There is no Member with this id any more.
    JustRemoved(i64),
    /// The 2FA of the Member with this id was turned off.
    JustWithout2fa(i64),
    /// The only Owner was to be one no longer.
    NeedsOwner,
    /// The 2FA of the Member with this id was to be turned off, but their User belongs to another Organisation too.
    ElsewhereToo(i64),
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
        self.member.role.may_manage(invitation.role)
    }

    /// The Roles that the Member may give.
    fn roles(&self) -> impl Iterator<Item = &'static Role> {
        let own = self.member.role;
        Role::ALL.iter().filter(move |role| own.may_manage(**role))
    }

    /// What to say once `changed` has another Role: "Ben is now an Admin."
    fn new_role_of(&self, changed: &Member) -> String {
        let role = changed.role.with_article();
        match self.is_own(changed) {
            true => format!("You are now {role}."),
            false => format!("{} is now {role}.", changed.user.name),
        }
    }

    /// The Member who just got another Role, if they are still there.
    fn changed(&self) -> Option<&Member> {
        let mut members = self.members.iter();
        members.find(|listed| Some(listed.id) == self.just_changed)
    }

    /// The Member whose 2FA was just turned off, if it still is.
    fn lost_2fa(&self) -> Option<&Member> {
        let mut without = self.members.iter().filter(|it| !it.user.uses_2fa);
        without.find(|listed| self.sees_2fa() && Some(listed.id) == self.just_without_2fa)
    }

    /// Whether the Member may see who uses 2FA.
    fn sees_2fa(&self) -> bool {
        self.member.role >= Role::Admin
    }

    /// The Channels that email the Member with the id `member`.
    fn emailing(&self, member: &Member) -> Vec<&EmailsMember> {
        self.emailing_id(member.id)
    }

    fn emailing_id(&self, member: i64) -> Vec<&EmailsMember> {
        let all = self.emailing.iter();
        all.filter(|it| it.member == member).collect()
    }

    /// The Notifications tab of the Project of `channel`.
    fn channels_of(&self, channel: &EmailsMember) -> Link {
        self.to(&format!("/projects/{}/notifications", channel.project))
    }

    /// The Channels that emailed the Member who was just removed.
    fn without_recipient(&self) -> Vec<&EmailsMember> {
        self.just_removed
            .map_or_else(Vec::new, |id| self.emailing_id(id))
    }

    /// Whether the one who was just removed is really not there.
    fn was_removed(&self) -> bool {
        let is_there = |id| self.members.iter().any(|listed| listed.id == id);
        self.just_removed.is_some_and(|id| !is_there(id))
    }

    fn is_own(&self, listed: &Member) -> bool {
        listed.id == self.member.id
    }

    /// Whether the Member may change the Role of another, who is `listed`, and remove them.
    fn may_manage(&self, listed: &Member) -> bool {
        !self.is_own(listed) && self.member.role.may_manage(listed.role)
    }

    /// The Roles that can be chosen for `listed`, each with whether it is at first. Owner is not among them, because
    /// making one is confirmed.
    fn roles_for(&self, listed: &Member) -> impl Iterator<Item = (Role, bool)> + use<> {
        let selected = listed.role.min(Role::Admin);
        let roles = Role::ALL.into_iter().filter(|role| *role < Role::Owner);
        roles.map(move |role| (role, role == selected))
    }

    fn may_make_owner(&self, listed: &Member) -> bool {
        listed.role < Role::Owner && self.member.role.may_manage(Role::Owner)
    }

    fn is_only_owner(&self, listed: &Member) -> bool {
        let mut owners = self.members.iter().filter(|it| it.role == Role::Owner);
        listed.role == Role::Owner && owners.all(|owner| owner.id == listed.id)
    }

    /// Whether the Member may turn off the 2FA of `listed`, who uses it.
    fn may_turn_off_2fa(&self, listed: &Member) -> bool {
        listed.user.uses_2fa && !self.elsewhere_too.contains(&listed.id)
    }

    /// The Member whose 2FA was to be turned off, and was not, because their User belongs to another Organisation too.
    fn kept_2fa(&self) -> Option<&Member> {
        let mut members = self.members.iter();
        members.find(|listed| Some(listed.id) == self.kept_2fa)
    }

    fn manage(&self, listed: &Member, action: &str) -> Link {
        self.to(&format!("{PAGE}/{}/{action}", listed.id))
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
    let id = |asked: Option<String>| asked?.parse().ok();
    let news = if let Some(invitation) = id(asked.invited) {
        News::JustSent(invitation)
    } else if let Some(member) = id(asked.changed) {
        News::JustChanged(member)
    } else if let Some(member) = id(asked.removed) {
        News::JustRemoved(member)
    } else if let Some(member) = id(asked.without_2fa) {
        News::JustWithout2fa(member)
    } else {
        News::None
    };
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
    let problem = match app.people.invite(&member, &email, role, way(&app)).await {
        Ok(invited) => return deliver(&app, &visit, &member, invited).await,
        Err(InviteError::Problem(problem)) => problem.to_owned(),
        Err(error) => limited(error)?,
    };
    let news = News::Refused(&email, role, &problem);
    let page = draw(&app, &visit, &member, news).await?;
    Ok((StatusCode::UNPROCESSABLE_ENTITY, page).into_response())
}

/// What to tell someone whose Invitation or new link was not made because of the Organisation's limits.
fn limited(error: InviteError) -> Result<String, Failure> {
    match error {
        InviteError::OverLimit(most) => Ok(format!(
            "This Organisation may make {} in 24 hours, and has made them. Try again later.",
            match most {
                1 => "1 Invitation".to_owned(),
                most => format!("{most} Invitations"),
            }
        )),
        InviteError::TryAgain => Ok(
            "The limits of this Organisation could not be read. Try again in a minute.".to_owned(),
        ),
        error => Err(error.into()),
    }
}

pub async fn resend(
    State(app): State<App>,
    visit: Visit,
    member: Member,
    InvitationId(invitation): InvitationId,
) -> Result<Response, Failure> {
    let why = match app
        .people
        .invite_again(&member, invitation, way(&app))
        .await
    {
        Ok(invited) => return deliver(&app, &visit, &member, invited).await,
        Err(error) => limited(error)?,
    };
    let page = draw(&app, &visit, &member, News::NotRenewed(&why)).await?;
    Ok((StatusCode::UNPROCESSABLE_ENTITY, page).into_response())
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
    Ok(app.redirect_in(&member.organisation, PAGE))
}

pub async fn change_role(
    State(app): State<App>,
    visit: Visit,
    member: Member,
    MemberId(changed): MemberId,
    Form(NewRole { role }): Form<NewRole>,
) -> Result<Response, Failure> {
    // The page offers nothing else.
    let role = Role::parse(&role).ok_or(Failure::NotFound)?;
    let changing = app.people.change_role(&member, changed, role).await;
    managed(
        &app,
        &visit,
        &member,
        changing,
        &format!("changed={changed}"),
    )
    .await
}

pub async fn remove(
    State(app): State<App>,
    visit: Visit,
    member: Member,
    MemberId(removed): MemberId,
) -> Result<Response, Failure> {
    let removing = match app.people.remove_member(&member, removed).await {
        // Someone else was quicker.
        Err(ManageError::Gone) => Ok(()),
        removing => removing,
    };
    managed(
        &app,
        &visit,
        &member,
        removing,
        &format!("removed={removed}"),
    )
    .await
}

pub async fn turn_off_2fa(
    State(app): State<App>,
    visit: Visit,
    member: Member,
    MemberId(other): MemberId,
) -> Result<Response, Failure> {
    let turning_off = app.people.turn_off_2fa_of(&member, other).await;
    if let Err(ManageError::ElsewhereToo) = turning_off {
        let page = draw(&app, &visit, &member, News::ElsewhereToo(other)).await?;
        return Ok((StatusCode::CONFLICT, page).into_response());
    }
    let news = format!("without_2fa={other}");
    managed(&app, &visit, &member, turning_off, &news).await
}

/// Leads back to the list, which says what `news` tells it, or says why nothing was changed.
async fn managed(
    app: &App,
    visit: &Visit,
    member: &Member,
    result: Result<(), ManageError>,
    news: &str,
) -> Result<Response, Failure> {
    match result {
        Ok(()) => {
            let list = format!("{PAGE}?{news}");
            Ok(app.redirect_in(&member.organisation, &list))
        }
        Err(ManageError::LastOwner) => {
            let page = draw(app, visit, member, News::NeedsOwner).await?;
            Ok((StatusCode::CONFLICT, page).into_response())
        }
        Err(ManageError::Oneself) => Ok(redirect(&app.links.of_installation(ACCOUNT))),
        Err(error) => Err(error.into()),
    }
}

impl From<ManageError> for Failure {
    fn from(error: ManageError) -> Self {
        match error {
            ManageError::Forbidden
            | ManageError::LastOwner
            | ManageError::Oneself
            | ManageError::ElsewhereToo => Self::Forbidden,
            ManageError::Gone => Self::NotFound,
            ManageError::Storage(error) => error.into(),
        }
    }
}

impl From<InviteError> for Failure {
    fn from(error: InviteError) -> Self {
        match error {
            InviteError::Forbidden => Self::Forbidden,
            InviteError::Problem(_) | InviteError::Gone => Self::NotFound,
            InviteError::OverLimit(_) | InviteError::TryAgain => Self::Forbidden,
            InviteError::Storage(error) => error.into(),
        }
    }
}

fn way(app: &App) -> Way {
    match app.mailer.is_on() {
        true => Way::ByEmail,
        false => Way::ByHand,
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
    // An Operator may have turned email on or off since the Invitation was made.
    let is_to_be_sent = invited.being_sent.is_some();
    let Some(mailer) = app.mailer.on().filter(|_| is_to_be_sent) else {
        let news = News::NewLink(&invited.email, &link);
        return draw(app, visit, member, news).await;
    };
    let address = format!("{PAGE}?invited={}", invited.id);
    // After that, the list says it.
    let of = Of::Organisation(member.organisation.id);
    wait_to_see(app, send(app, mailer, of, invited, link)).await;
    Ok(app.redirect_in(&member.organisation, &address))
}

/// Has the Invitation emailed. What it returns waits until that has worked or failed.
fn send(
    app: &App,
    mailer: &Mailer,
    of: Of,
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
    mailer.send_then(of, writing, sent);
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
    let (mut just_changed, mut just_removed, mut needs_owner) = (None, None, false);
    let (mut just_without_2fa, mut not_renewed, mut kept_2fa) = (None, None, None);
    let (mut email, mut role, mut problem) = ("", Role::Contributor, None);
    match news {
        News::None => {}
        News::Refused(typed, chosen, why) => (email, role, problem) = (typed, chosen, Some(why)),
        News::NewLink(email, link) => new_link = Some((email, link)),
        News::JustSent(id) => just_sent = Some(id),
        News::JustChanged(id) => just_changed = Some(id),
        News::JustRemoved(id) => just_removed = Some(id),
        News::JustWithout2fa(id) => just_without_2fa = Some(id),
        News::NeedsOwner => needs_owner = true,
        News::ElsewhereToo(id) => kept_2fa = Some(id),
        News::NotRenewed(why) => not_renewed = Some(why),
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
            is_operator: app.people.is_operator(member),
            open: Some(Tab::Members),
        },
        members: app.people.members(&member.organisation).await?,
        by_email: app.mailer.is_on(),
        to_turn_on_email: to_turn_on_email(app, visit, member),
        inviting,
        new_link,
        just_sent,
        just_changed,
        just_removed,
        just_without_2fa,
        needs_owner,
        kept_2fa,
        elsewhere_too: match app.links.holds_many() && member.role >= Role::Admin {
            true => app.people.elsewhere_too(&member.organisation).await?,
            false => HashSet::new(),
        },
        not_renewed,
        emailing: match member.role >= Role::Admin {
            true => app.channels.emailing_members(&member.organisation).await?,
            false => Vec::new(),
        },
    };
    let section = Some(Section::Organisation);
    frames::signed_in(visit, member, section, "Members", &middle)
}
