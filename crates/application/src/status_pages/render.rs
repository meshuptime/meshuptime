//! The port through which the admin API renders a status page as HTML (design D23): the public
//! listener's renderer implements it, so the API shows a page in the real theme without
//! depending on the `public-web` crate.

use bytes::Bytes;
use meshuptime_domain::status::PublicSummary;

/// Where an HTML preview's links point (its template context's `urls`), on the admin listener.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreviewLinks {
    /// The page itself (`urls.base`).
    pub base: String,
    /// The page's public summary (`urls.summary_json`).
    pub summary_json: String,
    /// The theme's assets, without a trailing slash (`urls.assets`).
    pub assets: String,
}

/// A theme file, served as it is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThemeAsset {
    pub bytes: Bytes,
    pub content_type: &'static str,
}

/// The theme could not render the page. The renderer has logged and counted why; the reason
/// is not for a response.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("the status page could not be rendered")]
pub struct RenderFailed;

/// This node's status page theme.
pub trait PageRenderer: Send + Sync {
    /// The theme's version: 12 hex digits of the digest of every template and asset.
    fn theme_version(&self) -> &str;

    /// `summary` as the public page would show it, with the "Preview — not published" banner
    /// and links as `links` says.
    fn render_preview(
        &self,
        summary: &PublicSummary,
        links: &PreviewLinks,
    ) -> Result<Bytes, RenderFailed>;

    /// The asset `file` of theme version `version`; `None` for any other version, or a file
    /// the theme does not have.
    fn asset(&self, version: &str, file: &str) -> Option<ThemeAsset>;
}
