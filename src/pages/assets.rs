//! The files in `assets/`, inside the binary. Each has a hash in its address, so a browser can keep it forever and
//! still gets a new version at once.
//!
//! A file of its own has the hash of its content: `/assets/app.<hash>.css`. InkFrame's release and the theme are served
//! as folders with one hash for all that is in them, `/assets/inkframe.<hash>/`, because their stylesheets name other
//! files by where those are beside them, and are served unchanged (ADR 0029).

use std::sync::LazyLock;

use axum::{
    body::Bytes,
    extract::{Path, State},
    http::{HeaderMap, HeaderValue, header},
    response::{IntoResponse, Response},
};
use flate2::{Compression, write::GzEncoder};
use sha2::{Digest, Sha256};

use super::{App, failure::Failure};
use crate::people::hex;

/// The files of `assets/` that are in the binary, each by its path there. `scripts/check-assets` finds them here.
macro_rules! in_binary {
    ($($path:literal,)*) => {
        [$(($path, include_bytes!(concat!("../../assets/", $path)).as_slice()),)*]
    };
}

/// What a page can ask for, and no more. InkFrame's Arabic font is left out, and `app.css` names none that needs it.
static FILES: [(&str, &[u8]); 21] = in_binary![
    "app.css",
    "live.js",
    "preview.js",
    "keys.js",
    "charts.js",
    "inkframe/bar-chart.js",
    "icons.svg",
    "inkframe/inkframe.css",
    "inkframe/base.css",
    "inkframe/fonts/bricolage-grotesque/bricolage-grotesque-latin.woff2",
    "inkframe/fonts/bricolage-grotesque/bricolage-grotesque-latin-ext.woff2",
    "inkframe/fonts/instrument-sans/instrument-sans-latin.woff2",
    "inkframe/fonts/instrument-sans/instrument-sans-latin-ext.woff2",
    "inkframe/fonts/instrument-sans/instrument-sans-latin-italic.woff2",
    "inkframe/fonts/instrument-sans/instrument-sans-latin-ext-italic.woff2",
    "inkframe/fonts/geist-mono/geist-mono-latin.woff2",
    "inkframe/fonts/geist-mono/geist-mono-latin-ext.woff2",
    "theme/theme.css",
    "theme/logo.svg",
    "theme/logo-dark.svg",
    "theme/favicon.svg",
];

/// The licences of what comes from others in the files above, each as it came. It is called `licences.txt`.
const LICENCES: &str = concat!(
    "Warder's pages are made with InkFrame, its fonts and icons from Lucide, each under a licence of its own.\n\n",
    "=== InkFrame, https://inkframe.ezolu.com ===\n\n",
    include_str!("../../assets/inkframe/LICENSE.md"),
    "\n=== The font Bricolage Grotesque ===\n\n",
    include_str!("../../assets/inkframe/fonts/bricolage-grotesque/LICENSE"),
    "\n=== The font Instrument Sans ===\n\n",
    include_str!("../../assets/inkframe/fonts/instrument-sans/LICENSE"),
    "\n=== The font Geist Mono ===\n\n",
    include_str!("../../assets/inkframe/fonts/geist-mono/LICENSE"),
    "\n=== The icons and the bug of the logo, from Lucide, https://lucide.dev ===\n\n",
    include_str!("../../assets/inkframe/icons/LICENSE"),
);

/// A file as browsers get it. Stylesheets and scripts are compressed once, here, and kept.
pub struct Served {
    media_type: &'static str,
    content: Bytes,
    compressed: Option<Bytes>,
}

impl Served {
    /// `extension` is the end of the file's name, which says what it is.
    pub fn new(extension: &str, content: &'static [u8]) -> Self {
        let (media_type, is_compressed) = match extension {
            "css" => ("text/css; charset=utf-8", true),
            "js" => ("text/javascript; charset=utf-8", true),
            "svg" => ("image/svg+xml", false),
            "txt" => ("text/plain; charset=utf-8", false),
            "woff2" => ("font/woff2", false),
            other => unreachable!("no media type for .{other}"),
        };
        Self {
            media_type,
            content: Bytes::from_static(content),
            compressed: is_compressed.then(|| compress(content)),
        }
    }

    fn answer(&self, asked: &HeaderMap) -> Response {
        let headers = [
            (header::CONTENT_TYPE, self.media_type),
            (header::CACHE_CONTROL, "public, max-age=31536000, immutable"),
        ];
        let Some(compressed) = &self.compressed else {
            return (headers, self.content.clone()).into_response();
        };
        let mut response = match takes_gzip(asked) {
            true => {
                let encoding = [(header::CONTENT_ENCODING, "gzip")];
                (headers, encoding, compressed.clone()).into_response()
            }
            false => (headers, self.content.clone()).into_response(),
        };
        // A cache on the way keeps the two apart.
        let vary = HeaderValue::from_static("accept-encoding");
        response.headers_mut().insert(header::VARY, vary);
        response
    }
}

fn compress(content: &[u8]) -> Bytes {
    use std::io::Write;
    let mut encoder = GzEncoder::new(Vec::new(), Compression::best());
    let compressed = encoder.write_all(content).and_then(|()| encoder.finish());
    compressed.expect("memory takes all").into()
}

/// Whether the browser says that it takes gzip, as each does. `gzip;q=0` says that it does not.
fn takes_gzip(asked: &HeaderMap) -> bool {
    let values = asked.get_all(header::ACCEPT_ENCODING).iter();
    let mut offers = values
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','));
    offers.any(|offer| {
        let mut parts = offer.split(';').map(str::trim);
        let is_gzip = parts
            .next()
            .is_some_and(|it| it.eq_ignore_ascii_case("gzip"));
        let mut weights = parts.filter_map(|it| it.strip_prefix("q=")?.parse::<f32>().ok());
        is_gzip && weights.all(|weight| weight > 0.0)
    })
}

/// `stem` with a hash of `parts`, so that it changes with any of them.
pub fn with_hash<'a>(stem: &str, parts: impl IntoIterator<Item = &'a [u8]>) -> String {
    let mut hash = Sha256::new();
    for part in parts {
        hash.update(part);
    }
    format!("{stem}.{}", hex(&hash.finalize()[..8]))
}

struct Asset {
    /// Its path in `assets/`.
    path: &'static str,
    address: String,
    served: Served,
}

static ASSETS: LazyLock<Vec<Asset>> = LazyLock::new(|| {
    let licences = ("licences.txt", LICENCES.as_bytes());
    let files = FILES.into_iter().chain([licences]);
    let asset = |(path, content): (&'static str, &'static [u8])| {
        let (stem, extension) = path.rsplit_once('.').expect("a file has an extension");
        let name = match path.split_once('/') {
            Some((folder, within)) => {
                let is_beside =
                    |it: &&(&str, _)| it.0.split_once('/').is_some_and(|it| it.0 == folder);
                let beside = FILES.iter().filter(is_beside);
                let parts = beside.flat_map(|(path, content)| [path.as_bytes(), *content]);
                format!("{}/{within}", with_hash(folder, parts))
            }
            None => format!("{}.{extension}", with_hash(stem, [content])),
        };
        Asset {
            path,
            address: format!("/assets/{name}"),
            served: Served::new(extension, content),
        }
    };
    files.map(asset).collect()
});

/// The address of the file at `path` in `assets/`, for the functions that build links.
pub fn address(path: &str) -> &'static str {
    let asset = ASSETS.iter().find(|asset| asset.path == path);
    &asset.expect("a file in the list above").address
}

/// One of the core's files, or of the Extension's.
pub async fn serve(
    State(app): State<App>,
    Path(name): Path<String>,
    asked: HeaderMap,
) -> Result<Response, Failure> {
    let served = at(&name).or_else(|| app.added.asset(&name));
    let served = served.ok_or(Failure::NotFound)?;
    Ok(served.answer(&asked))
}

/// A file in one of the folders.
pub async fn serve_in_folder(
    Path((folder, within)): Path<(String, String)>,
    asked: HeaderMap,
) -> Result<Response, Failure> {
    let served = at(&format!("{folder}/{within}")).ok_or(Failure::NotFound)?;
    Ok(served.answer(&asked))
}

fn at(name: &str) -> Option<&'static Served> {
    let is_there = |asset: &&Asset| asset.address.strip_prefix("/assets/") == Some(name);
    Some(&ASSETS.iter().find(is_there)?.served)
}
