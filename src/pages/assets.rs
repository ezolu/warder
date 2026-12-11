//! The files in `assets/`, inside the binary. Each has a hash of its content in its address, so a
//! browser can keep it forever and still gets a new version at once.

use std::sync::LazyLock;

use axum::{
    extract::{Path, State},
    http::header,
    response::{IntoResponse, Response},
};
use sha2::{Digest, Sha256};

use super::{App, failure::Failure};
use crate::people::hex;

struct Asset {
    file: &'static str,
    media_type: &'static str,
    content: &'static str,
    /// The last part of its address.
    name: String,
}

static ASSETS: LazyLock<[Asset; 7]> = LazyLock::new(|| {
    [
        (
            "app.css",
            "text/css; charset=utf-8",
            include_str!("../../assets/app.css"),
        ),
        (
            "live.js",
            "text/javascript; charset=utf-8",
            include_str!("../../assets/live.js"),
        ),
        (
            "preview.js",
            "text/javascript; charset=utf-8",
            include_str!("../../assets/preview.js"),
        ),
        (
            "keys.js",
            "text/javascript; charset=utf-8",
            include_str!("../../assets/keys.js"),
        ),
        (
            "icons.svg",
            "image/svg+xml",
            include_str!("../../assets/icons.svg"),
        ),
        (
            "logo.svg",
            "image/svg+xml",
            include_str!("../../assets/logo.svg"),
        ),
        (
            "icons-licence.txt",
            "text/plain; charset=utf-8",
            include_str!("../../assets/icons-licence.txt"),
        ),
    ]
    .map(|(file, media_type, content)| {
        let (stem, extension) = file.rsplit_once('.').expect("a file has an extension");
        let hash = hex(&Sha256::digest(content)[..8]);
        Asset {
            file,
            media_type,
            content,
            name: format!("{stem}.{hash}.{extension}"),
        }
    })
});

/// The address of `file`, for the functions that build links.
pub fn address(file: &str) -> String {
    let asset = ASSETS.iter().find(|asset| asset.file == file);
    format!("/assets/{}", asset.expect("a file in the list above").name)
}

/// One of the core's files, or of the Extension's.
pub async fn serve(State(app): State<App>, Path(name): Path<String>) -> Result<Response, Failure> {
    let asset = ASSETS.iter().find(|asset| asset.name == name);
    let asset = asset.map(|asset| (asset.media_type, asset.content));
    let (media_type, content) = asset
        .or_else(|| app.added.asset(&name))
        .ok_or(Failure::NotFound)?;
    let headers = [
        (header::CONTENT_TYPE, media_type),
        (header::CACHE_CONTROL, "public, max-age=31536000, immutable"),
    ];
    Ok((headers, content).into_response())
}
