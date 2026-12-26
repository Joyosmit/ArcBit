//! UI-only state: sidebar filters, table sorting, speed history ring buffer, modals,
//! and GPU-light piece-heatmap downsampling.

use arcbit_core::{
    DownloadOrder, FilePriority, InfoHash, PieceVisualState, SessionConfig, TorrentMetainfo,
    TorrentSnapshot, TorrentState,
};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::time::Instant;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SidebarFilter {
    All,
    Downloading,
    Seeding,
    Completed,
    Paused,
    Active,
    Error,
}

impl SidebarFilter {
    pub fn matches(&self, t: &TorrentSnapshot) -> bool {
        match self {
            SidebarFilter::All => true,
            SidebarFilter::Downloading => matches!(
                t.state,
                TorrentState::Downloading
                    | TorrentState::FetchingMetadata
                    | TorrentState::Checking { .. }
            ),
            SidebarFilter::Seeding => matches!(t.state, TorrentState::Seeding),
            SidebarFilter::Completed => t.progress >= 0.9999,
            SidebarFilter::Paused => matches!(t.state, TorrentState::Paused),
            SidebarFilter::Active => t.dl_speed > 0 || t.ul_speed > 0,
            SidebarFilter::Error => matches!(t.state, TorrentState::Error(_)),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortColumn {
    Name,
    Size,
    Progress,
    Status,
    Seeds,
    Peers,
    DownSpeed,
    UpSpeed,
    Eta,
    Ratio,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InspectorTab {
    General,
    Pieces,
    Files,
    Peers,
    Trackers,
    Speed,
}

pub struct AddTorrentModal {
    pub raw_bytes: Vec<u8>,
    pub meta: TorrentMetainfo,
    pub save_dir: PathBuf,
    pub start_paused: bool,
    pub sequential: bool,
    pub first_last_first: bool,
    pub file_priorities: Vec<FilePriority>,
}

pub struct AddMagnetModal {
    pub uri: String,
    pub save_dir: PathBuf,
    pub start_paused: bool,
    pub sequential: bool,
    pub first_last_first: bool,
    pub error: Option<String>,
}

pub struct RemoveModal {
    pub info_hash: InfoHash,
    pub name: String,
    pub delete_files: bool,
}

pub struct SettingsModal {
    pub draft: SessionConfig,
    pub dl_limit_kib: String,
    pub ul_limit_kib: String,
    pub port_text: String,
    pub max_peers_text: String,
}

pub struct UiState {
    pub dark_mode: bool,
    pub filter: SidebarFilter,
    pub search_query: String,
    pub sort_col: SortColumn,
    pub sort_asc: bool,
    pub selected: Option<InfoHash>,
    pub inspector_tab: InspectorTab,
    pub show_inspector: bool,

    // Rolling 120-second speed history (seconds_since_start, dl_kib_s, ul_kib_s)
    pub start_time: Instant,
    pub last_sample_time: Instant,
    pub speed_history: VecDeque<(f64, f64, f64)>,

    // Per-torrent quick limit input drafts
    pub torrent_dl_limit_kib: String,
    pub torrent_ul_limit_kib: String,
    pub last_limit_draft_hash: Option<InfoHash>,

    // Active modals
    pub add_torrent_modal: Option<AddTorrentModal>,
    pub add_magnet_modal: Option<AddMagnetModal>,
    pub remove_modal: Option<RemoveModal>,
    pub settings_modal: Option<SettingsModal>,
    pub toast_message: Option<(String, Instant)>,
}

impl UiState {
    pub fn new(dark_mode: bool) -> Self {
        let now = Instant::now();
        Self {
            dark_mode,
            filter: SidebarFilter::All,
            search_query: String::new(),
            sort_col: SortColumn::Name,
            sort_asc: true,
            selected: None,
            inspector_tab: InspectorTab::General,
            show_inspector: true,
            start_time: now,
            last_sample_time: now,
            speed_history: VecDeque::with_capacity(240),
            torrent_dl_limit_kib: String::new(),
            torrent_ul_limit_kib: String::new(),
            last_limit_draft_hash: None,
            add_torrent_modal: None,
            add_magnet_modal: None,
            remove_modal: None,
            settings_modal: None,
            toast_message: None,
        }
    }

    pub fn toast(&mut self, msg: impl Into<String>) {
        self.toast_message = Some((msg.into(), Instant::now()));
    }

    pub fn record_speed_sample(&mut self, dl_bps: u64, ul_bps: u64) {
        if self.last_sample_time.elapsed().as_millis() < 500 {
            return;
        }
        self.last_sample_time = Instant::now();
        let t = self.start_time.elapsed().as_secs_f64();
        self.speed_history
            .push_back((t, dl_bps as f64 / 1024.0, ul_bps as f64 / 1024.0));
        while self.speed_history.len() > 240 {
            self.speed_history.pop_front();
        }
    }

    pub fn toggle_sort(&mut self, col: SortColumn) {
        if self.sort_col == col {
            self.sort_asc = !self.sort_asc;
        } else {
            self.sort_col = col;
            self.sort_asc = true;
        }
    }

    pub fn filtered_and_sorted<'a>(&self, torrents: &'a [TorrentSnapshot]) -> Vec<&'a TorrentSnapshot> {
        let q = self.search_query.trim().to_ascii_lowercase();
        let mut list: Vec<&TorrentSnapshot> = torrents
            .iter()
            .filter(|t| self.filter.matches(t))
            .filter(|t| q.is_empty() || t.name.to_ascii_lowercase().contains(&q))
            .collect();

        list.sort_by(|a, b| {
            let ord = match self.sort_col {
                SortColumn::Name => a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()),
                SortColumn::Size => a.total_size.cmp(&b.total_size),
                SortColumn::Progress => a
                    .progress
                    .partial_cmp(&b.progress)
                    .unwrap_or(std::cmp::Ordering::Equal),
                SortColumn::Status => a.state.label().cmp(b.state.label()),
                SortColumn::Seeds => a.connected_seeds.cmp(&b.connected_seeds),
                SortColumn::Peers => a.connected_peers.cmp(&b.connected_peers),
                SortColumn::DownSpeed => a.dl_speed.cmp(&b.dl_speed),
                SortColumn::UpSpeed => a.ul_speed.cmp(&b.ul_speed),
                SortColumn::Eta => a.eta_secs.unwrap_or(u64::MAX).cmp(&b.eta_secs.unwrap_or(u64::MAX)),
                SortColumn::Ratio => a
                    .ratio
                    .partial_cmp(&b.ratio)
                    .unwrap_or(std::cmp::Ordering::Equal),
            };
            if self.sort_asc {
                ord
            } else {
                ord.reverse()
            }
        });
        list
    }
}

/// Downsample arbitrary piece counts (even 50,000+ pieces) into at most `max_buckets` cells
/// so integrated / software GPUs never choke on tens of thousands of quads.
pub fn downsample_pieces(states: &[PieceVisualState], max_buckets: usize) -> Vec<PieceVisualState> {
    if states.len() <= max_buckets || max_buckets == 0 {
        return states.to_vec();
    }
    let mut out = Vec::with_capacity(max_buckets);
    for b in 0..max_buckets {
        let start = (b * states.len()) / max_buckets;
        let end = (((b + 1) * states.len()) / max_buckets).max(start + 1);
        let slice = &states[start..end.min(states.len())];
        // Priority: InProgress > Verified (if all verified) > Missing > Skipped
        let cell = if slice.iter().any(|&s| s == PieceVisualState::InProgress) {
            PieceVisualState::InProgress
        } else if slice.iter().all(|&s| s == PieceVisualState::Verified) {
            PieceVisualState::Verified
        } else if slice.iter().all(|&s| s == PieceVisualState::Skipped) {
            PieceVisualState::Skipped
        } else if slice.iter().any(|&s| s == PieceVisualState::Verified) {
            PieceVisualState::InProgress
        } else {
            PieceVisualState::Missing
        };
        out.push(cell);
    }
    out
}

pub fn make_download_order(sequential: bool, first_last_first: bool) -> DownloadOrder {
    if sequential {
        DownloadOrder::Sequential { first_last_first }
    } else {
        DownloadOrder::RarestFirst
    }
}
