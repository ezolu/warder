//! An authenticator app: it scans the QR code on a page and then shows codes.

use std::time::Duration;

use aws_lc_rs::hmac;

use super::{
    browser::{Browser, Page},
    people::PASSWORD,
    server::TestServer,
};

/// How long the app shows each code.
pub const STEP: Duration = Duration::from_secs(30);

#[derive(Clone)]
pub struct Authenticator {
    /// All that the QR code says.
    pub scanned: url::Url,
    key: Vec<u8>,
}

impl Authenticator {
    /// Scans the QR code on `page`, as it is drawn there.
    #[track_caller]
    pub fn scan(page: &Page) -> Self {
        let tags = page.tags();
        let at = tags
            .iter()
            .position(|tag| tag.attributes.get("class").is_some_and(|it| it == "qr"));
        let at = at.unwrap_or_else(|| panic!("no QR code on {}: {}", page.address, page.html));
        let view = &tags[at].attributes["viewBox"];
        let view: Vec<i32> = view.split(' ').map(|it| it.parse().unwrap()).collect();
        let [left, top, width, height] = view[..] else {
            panic!("{view:?}");
        };
        // Each dark square is `M<x> <y>h1v1h-1z`.
        let squares = tags[at + 1].attributes["d"].split('M').skip(1);
        let squares: std::collections::BTreeSet<(i32, i32)> = squares
            .map(|square| {
                let (x, y) = square
                    .strip_suffix("h1v1h-1z")
                    .unwrap()
                    .split_once(' ')
                    .unwrap();
                (x.parse().unwrap(), y.parse().unwrap())
            })
            .collect();
        // A camera sees more than one dot of each.
        let scale = 4;
        let [width, height] = [width, height].map(|it| usize::try_from(it).unwrap() * scale);
        let is_dark = |x: usize, y: usize| {
            let [x, y] = [x, y].map(|it| i32::try_from(it / scale).unwrap());
            squares.contains(&(x + left, y + top))
        };
        let mut image = rqrr::PreparedImage::prepare_from_bitmap(width, height, is_dark);
        let (_, text) = image.detect_grids()[0].decode().unwrap();
        let scanned: url::Url = text.parse().unwrap();
        let secret = scanned.query_pairs().find(|(name, _)| name == "secret");
        Self {
            key: from_base32(&secret.unwrap().1),
            scanned,
        }
    }

    /// What it shows now.
    pub fn code(&self, server: &TestServer) -> String {
        self.code_at(server.clock.now().as_second())
    }

    /// What it shows `seconds` after 1970.
    pub fn code_at(&self, seconds: i64) -> String {
        let key = hmac::Key::new(hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY, &self.key);
        let hash = hmac::sign(&key, &(seconds / 30).to_be_bytes());
        let hash = hash.as_ref();
        let start = usize::from(hash[19] & 15);
        let number = u32::from_be_bytes(hash[start..start + 4].try_into().unwrap());
        format!("{:06}", (number & 0x7fff_ffff) % 1_000_000)
    }

    /// Waits until it shows another code, and returns that.
    pub fn next_code(&self, server: &TestServer) -> String {
        server.clock.advance(STEP);
        self.code(server)
    }

    /// A code that it does not show in the minutes around now.
    pub fn wrong_code(&self, server: &TestServer) -> String {
        let now = server.clock.now().as_second();
        let shown: Vec<_> = (-5..=5).map(|step| self.code_at(now + step * 30)).collect();
        let mut codes = (0..).map(|number| format!("{number:06}"));
        codes.find(|code| !shown.contains(code)).unwrap()
    }
}

fn from_base32(text: &str) -> Vec<u8> {
    let (mut bytes, mut held, mut bits) = (Vec::new(), 0_u32, 0);
    for letter in text.bytes() {
        let value = match letter {
            b'A'..=b'Z' => letter - b'A',
            b'2'..=b'7' => letter - b'2' + 26,
            _ => panic!("{text} is not base32"),
        };
        held = (held << 5 | u32::from(value)) & 0xfff;
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            bytes.push((held >> bits & 0xff) as u8);
        }
    }
    bytes
}

/// Sets 2FA up for whoever uses `browser`, and returns their app and their recovery codes.
pub async fn set_up_2fa(
    browser: &mut Browser,
    server: &TestServer,
) -> (Authenticator, Vec<String>) {
    let page = browser.open("/account/2fa").await;
    let app = Authenticator::scan(&page);
    let typed = [("password", PASSWORD), ("code", &*app.code(server))];
    let done = browser.submit(&page, "Turn on 2FA", &typed).await;
    (app, recovery_codes(&done))
}

/// Those that `page` shows.
#[track_caller]
pub fn recovery_codes(page: &Page) -> Vec<String> {
    page.shows("<h1>Save your recovery codes</h1>");
    let codes = page.code();
    codes[0].lines().map(str::to_owned).collect()
}
