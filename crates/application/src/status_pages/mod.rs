//! Status pages for the admin API and the public listener (design D1–D4, D8–D13): documents
//! of type `status_page` over the generic config-document core, with everything the console
//! shows computed here (claims and conflicts, problems, sizes, URLs, filters, sorts, counts,
//! live states and previews); the catalog of live pages and announcements; and the board of
//! per-page public summaries.

mod announcements;
mod board;
mod catalog;
mod render;
mod service;

pub use announcements::{
    AnnouncementCreated, AnnouncementFilter, AnnouncementOrder, AnnouncementPosition,
    AnnouncementProblem, AnnouncementProblemCode, AnnouncementService, AnnouncementView,
    AnnouncementsSummary, PageLabel,
};
pub use board::{
    BOARD_COALESCE, BOARD_TICK, BoardStats, CREATED_RETRY_MS, PageSnapshot, StatusBoard,
};
pub use catalog::{CATALOG_POLL, CATALOG_RELOAD_MS, CatalogPages, StatusCatalog};
pub use render::{PageRenderer, PreviewLinks, RenderFailed, ThemeAsset};
pub use service::{
    OverallCounts, PageComponentView, PageProblem, PageProblemCode, PageSectionView, PageSize,
    PageUrls, PreviewConflict, SortOrder, StatusPageCreated, StatusPageFilter, StatusPageKey,
    StatusPagePosition, StatusPagePreview, StatusPageService, StatusPageSort, StatusPageView,
    StatusPagesSummary,
};
