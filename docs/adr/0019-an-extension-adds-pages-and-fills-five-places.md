# An Extension adds pages, and fills five places in the core's own

Superseded in part by ADR 0030: of the core's styles, an Extension's pages may use InkFrame's and a named part of `app.css`, and two of a banner's tones have new names.

A binary built on the core (ADR 0017) can add pages that look and behave like Warder's, without copying a template, and can add to the core's pages in five places. It can only add: it never replaces or changes a core page. Warder's own binary adds nothing, and its pages and addresses are the plain ones.

**Whole pages.** An Extension renders only the middle of its page, with its own templates. A function of the core puts the frame around it. There are two frames: the signed-in one, with the side rail, tabs and footer, and the split one of the sign-in page.

**Five places.** On each full page the core asks the Extension what it adds, and gives it the page's address, the User, their Organisations, the current Organisation and the Member's Role. The answer is data, such as a label, an address, an icon or a tone. The core draws and escapes it.

1. A menu at the top of the side rail. It takes the place of Warder's name there: the logo stays, with the menu's label beside it.
2. A banner above the content.
3. Tabs in the Organisation's area and in the Operator area.
4. Links in the account menu and under the sign-in form.
5. The text on the page of a Closed Organisation (ADR 0018).

The default is nothing in any of them. The Extension may not use the network to answer. If it fails, the page opens without the additions and the error is logged; the page of a Closed Organisation then says only that it is closed.

**Who may open a page.** Each page is registered with who may open it: anyone, any signed-in User, Members with a given Role or above, or Operators. There is no default, so the choice cannot be forgotten. The core then checks what it checks on its own pages: the session, the Role, required 2FA, a Closed Organisation, and that a form was sent from Warder. A request from another server, which has no session, is registered as a separate kind, an **outside call**. The core checks none of this for it, and the Extension must verify the sender itself.

**Addresses that clash.** If an Extension registers an address the core already has, the server does not start.

**Styles and icons.** An Extension's pages use the core's classes, icons and script. It may pass one stylesheet and one icon file of its own, which the core serves as it serves its own. The stylesheet is loaded only on the Extension's pages. It adds no JavaScript.

**Forms that lead to another site.** The content security policy lets a form lead only to Warder itself, and some browsers apply that to a redirect after the form too. An Extension may list other sites its forms lead to, and they are allowed on its own pages only. Nothing else in the policy can be changed.

## With many Organisations

**The Organisation is in the address.** When the switch for many Organisations is on (ADR 0017), an address that shows or changes one Organisation's data starts with `/o/<id>`, where the id is short, generated and never changes. One step in front of the routes reads the id, checks that the User is a Member, removes the prefix and passes the request on, so every page has one route whichever binary serves it.

- An unknown Organisation and one the User does not belong to give the same "not found". So does a Project under another Organisation's address, and an Organisation's page without the prefix.
- Signing in, password reset, accepting an Invitation, the User's own Account and the Operator's pages are outside any Organisation. DSNs do not change.
- Every link, redirect and emailed link is built by one of two functions: one for an address in a given Organisation, one for an address of the installation. With one Organisation both give plain addresses. Both keep the path of the installation's base URL.

**Outside an Organisation** a signed-in User sees the side rail with its top menu and the account menu, but no Project links. Self-health and the server's settings are in an **Operator area** with tabs of its own. With one Organisation, they stay with the Organisation's tabs.

**`/`** opens the sign-in page, or the Organisation last used in this browser, which a cookie remembers so that switching writes nothing to disk. Without the cookie, or if the User is no longer a Member there, it opens the one they joined first. A User with no Organisation is sent to an address the Extension gives at start. Someone who followed a link while signed out reaches that page after signing in.

**First-run setup** is off.

## Considered Options

- **Let an Extension's templates extend the core's.** askama looks for templates in the crate being compiled, so the core's would have to be copied into the other build, and would drift.
- **Let an Extension fill the places with HTML.** More freedom, but each Extension would then answer for escaping, accessibility and looks inside the core's pages.
- **Let an Extension replace a page.** A core release could then change which page people see without anyone noticing.
- **Let an Extension check access to its own pages.** One forgotten check opens a page.
- **Register every route twice, with and without the prefix.** Two lists to keep the same.
- **Guess the Organisation when the prefix is missing.** It could open the wrong one.
- **Store the last Organisation with the User.** It would follow them to a new browser, at the cost of a write for each switch.

## Consequences

- A sixth place needs a change to the core.
- No page, redirect or email may write an address by hand. A test renders every page under a prefix and looks for links without it.
- Work outside a request, such as sending a Notification, must know which Organisation it is for to build a link.
- The redirect after a form is tested in Chrome, Firefox and Safari.
- The core's class names are used outside this repo. Like the rest of the interface they may change in any release, and the release notes say so.
