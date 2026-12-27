//! Storage data model shared by the collectors (`storage::*`) and the UI (`storui::*`).
//! Plain data only; the UI reads `Arc` snapshots via `StorHub::view()`.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// History length for storage sparklines (one sample per second).
pub const STOR_HIST: usize = 90;

pub fn push_hist(h: &mut VecDeque<f32>, v: f32) {
    while h.len() >= STOR_HIST {
        h.pop_front();
    }
    h.push_back(v);
}

// ------------------------------------------------------------------ volumes

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum DriveKind {
    #[default]
    Fixed,
    Removable,
    Network,
    Optical,
    RamDisk,
    Unknown,
}

impl DriveKind {
    pub fn label(self) -> &'static str {
        match self {
            DriveKind::Fixed => "Local disk",
            DriveKind::Removable => "Removable",
            DriveKind::Network => "Network drive",
            DriveKind::Optical => "Optical drive",
            DriveKind::RamDisk => "RAM disk",
            DriveKind::Unknown => "Drive",
        }
    }
}

/// A mounted volume (what Explorer calls a drive).
#[derive(Clone, Debug, Default)]
pub struct Volume {
    /// Drive letter, e.g. 'C'. None for volumes mounted only in a folder or not at all.
    pub letter: Option<char>,
    /// Root path used for APIs: "C:\\" (or the folder mount point).
    pub root: String,
    /// "\\\\?\\Volume{guid}\\".
    pub guid_path: String,
    pub label: String,
    /// "NTFS", "ReFS", "exFAT", "FAT32"…
    pub fs: String,
    pub kind: DriveKind,
    /// Bytes.
    pub total: u64,
    /// Free bytes available to this user.
    pub free: u64,
    pub cluster: u32,
    pub serial: u32,
    pub read_only: bool,
    pub compressed: bool,
    /// Holds the running Windows installation.
    pub is_system: bool,
    pub has_pagefile: bool,
    /// Physical disk numbers this volume lives on (usually one).
    pub disks: Vec<u32>,
    /// Live throughput (bytes/s) and busy time (0..=100) from performance counters.
    pub read_ps: f64,
    pub write_ps: f64,
    pub active: f32,
}

impl Volume {
    pub fn used(&self) -> u64 {
        self.total.saturating_sub(self.free)
    }
    pub fn fill(&self) -> f32 {
        if self.total == 0 { 0.0 } else { (self.used() as f64 / self.total as f64) as f32 }
    }
    /// "C:" or the label/root for letterless volumes.
    pub fn short_name(&self) -> String {
        match self.letter {
            Some(l) => format!("{l}:"),
            None if !self.label.is_empty() => self.label.clone(),
            None => self.root.clone(),
        }
    }
    /// "Windows (C:)" style display name.
    pub fn display_name(&self) -> String {
        let label = if !self.label.is_empty() {
            self.label.clone()
        } else if self.is_system {
            "Windows".to_owned()
        } else {
            self.kind.label().to_owned()
        };
        match self.letter {
            Some(l) => format!("{label} ({l}:)"),
            None => label,
        }
    }
}

// ------------------------------------------------------------------ physical disks

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Media {
    Ssd,
    Hdd,
    #[default]
    Unknown,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Bus {
    Nvme,
    Sata,
    Usb,
    Sas,
    Scsi,
    Raid,
    SdCard,
    Virtual,
    #[default]
    Unknown,
}

impl Bus {
    pub fn label(self) -> &'static str {
        match self {
            Bus::Nvme => "NVMe",
            Bus::Sata => "SATA",
            Bus::Usb => "USB",
            Bus::Sas => "SAS",
            Bus::Scsi => "SCSI",
            Bus::Raid => "RAID",
            Bus::SdCard => "SD card",
            Bus::Virtual => "Virtual",
            Bus::Unknown => "Unknown bus",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum PartStyle {
    Gpt,
    Mbr,
    Raw,
    #[default]
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub enum PartKind {
    /// EFI system partition.
    Efi,
    /// Microsoft reserved.
    Msr,
    /// Basic data (normal volume).
    #[default]
    Data,
    Recovery,
    /// Free space between/after partitions.
    Unallocated,
    Other(String),
}

#[derive(Clone, Debug, Default)]
#[allow(dead_code)] // complete partition facts from the backend; the UI shows a subset
pub struct Partition {
    pub number: u32,
    pub offset: u64,
    pub length: u64,
    pub kind: PartKind,
    /// Drive letter of the volume on it, if any.
    pub letter: Option<char>,
    pub label: String,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum HealthStatus {
    Healthy,
    Warning,
    Failing,
    #[default]
    Unknown,
}

#[derive(Clone, Debug, Default)]
pub struct Health {
    pub status: HealthStatus,
    /// NVMe "percentage used" (wear), 0..=255.
    pub wear_percent: Option<u8>,
    pub available_spare: Option<u8>,
    pub power_on_hours: Option<u64>,
    pub power_cycles: Option<u64>,
    pub unsafe_shutdowns: Option<u64>,
    pub media_errors: Option<u64>,
    /// Lifetime bytes.
    pub data_read: Option<u64>,
    pub data_written: Option<u64>,
    /// Some details need administrator rights.
    pub needs_admin: bool,
    /// It hasn't been read yet: that is going on, or the disk is asleep.
    pub unread: bool,
    pub note: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct Disk {
    /// PhysicalDriveN.
    pub number: u32,
    /// "Samsung SSD 980 1TB".
    pub model: String,
    pub serial: String,
    pub firmware: String,
    pub bus: Bus,
    pub media: Media,
    pub size: u64,
    pub removable: bool,
    pub trim: Option<bool>,
    pub style: PartStyle,
    /// Ordered by offset; gaps of meaningful size appear as PartKind::Unallocated.
    pub partitions: Vec<Partition>,
    pub temperature_c: Option<f32>,
    pub temperature_warn_c: Option<f32>,
    pub health: Health,
    /// Live, from performance counters.
    pub active: f32,
    pub read_ps: f64,
    pub write_ps: f64,
    pub queue: f32,
    /// Average time per transfer.
    pub latency_ms: f32,
    pub active_hist: VecDeque<f32>,
    pub read_hist: VecDeque<f32>,
    pub write_hist: VecDeque<f32>,
}

impl Disk {
    /// "NVMe SSD", "SATA HDD"…
    pub fn kind_label(&self) -> String {
        let m = match self.media {
            Media::Ssd => "SSD",
            Media::Hdd => "HDD",
            Media::Unknown => "drive",
        };
        format!("{} {m}", self.bus.label())
    }
}

/// Volumes, disks and live activity.
#[derive(Clone, Debug, Default)]
pub struct Drives {
    pub volumes: Vec<Volume>,
    pub disks: Vec<Disk>,
    /// Whole-machine disk throughput (bytes/s) history.
    pub read_hist: VecDeque<f32>,
    pub write_hist: VecDeque<f32>,
    pub updated: Option<Instant>,
    pub disks_updated: Option<Instant>,
    /// When the live rates were last measured (not set by a first sample, which has nothing to compare with).
    pub rates_updated: Option<Instant>,
    pub error: Option<String>,
}

#[allow(dead_code)] // summary helpers for pages
impl Drives {
    pub fn total(&self) -> u64 {
        self.volumes.iter().filter(|v| v.kind == DriveKind::Fixed).map(|v| v.total).sum()
    }
    pub fn free(&self) -> u64 {
        self.volumes.iter().filter(|v| v.kind == DriveKind::Fixed).map(|v| v.free).sum()
    }
    pub fn disk(&self, number: u32) -> Option<&Disk> {
        self.disks.iter().find(|d| d.number == number)
    }
}

// ------------------------------------------------------------------ space analyzer

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum NodeKind {
    Dir,
    File,
    /// Many small files of one folder, aggregated into one node.
    SmallFiles,
}

/// Index into `SpaceTree::nodes`.
pub type NodeId = u32;
pub const NO_NODE: NodeId = u32::MAX;

#[derive(Clone, Debug)]
pub struct Node {
    pub name: Box<str>,
    pub kind: NodeKind,
    /// Total logical size of everything beneath (bytes).
    pub size: u64,
    /// Files beneath (for SmallFiles: how many were aggregated).
    pub files: u32,
    pub dirs: u32,
    pub parent: NodeId,
    /// Sorted by size, largest first.
    pub children: Vec<NodeId>,
    /// Newest modification time beneath, unix seconds.
    pub modified: u64,
    /// Access was denied for this folder (its size is unknown / partial).
    pub denied: bool,
    /// Removed by the user (moved to the Recycle Bin) — kept so indices stay valid.
    pub removed: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum Category {
    Video,
    Image,
    Audio,
    Document,
    Archive,
    DiskImage,
    App,
    Code,
    /// Machine-learning models (gguf, safetensors…).
    Model,
    Game,
    System,
    Other,
}

impl Category {
    pub const ALL: [Category; 12] = [
        Category::Video,
        Category::Image,
        Category::Audio,
        Category::Document,
        Category::Archive,
        Category::DiskImage,
        Category::App,
        Category::Code,
        Category::Model,
        Category::Game,
        Category::System,
        Category::Other,
    ];
    pub fn label(self) -> &'static str {
        match self {
            Category::Video => "Videos",
            Category::Image => "Pictures",
            Category::Audio => "Music & audio",
            Category::Document => "Documents",
            Category::Archive => "Archives",
            Category::DiskImage => "Disk images",
            Category::App => "Apps",
            Category::Code => "Code & dev",
            Category::Model => "AI models",
            Category::Game => "Games",
            Category::System => "System",
            Category::Other => "Other",
        }
    }
}

#[derive(Clone, Debug)]
pub struct SpaceTree {
    /// The scanned folder, e.g. "C:\\".
    pub root_path: String,
    pub nodes: Vec<Node>,
    /// Always 0.
    pub root: NodeId,
    /// (category, bytes, files), largest first.
    pub categories: Vec<(Category, u64, u64)>,
    /// Largest individual files, largest first.
    pub largest: Vec<NodeId>,
    pub denied_dirs: u32,
    #[allow(dead_code)] // reported by the analyzer; not shown yet
    pub skipped_links: u32,
    pub elapsed: Duration,
    /// Unix seconds.
    pub scanned_at: u64,
}

impl SpaceTree {
    pub fn node(&self, id: NodeId) -> Option<&Node> {
        self.nodes.get(id as usize)
    }
    /// Full path of a node ("C:\\Users\\me\\Videos").
    pub fn path(&self, id: NodeId) -> String {
        let mut parts = Vec::new();
        let mut cur = id;
        while cur != NO_NODE && cur != self.root {
            let Some(n) = self.node(cur) else { break };
            parts.push(&*n.name);
            cur = n.parent;
        }
        let mut p = self.root_path.trim_end_matches('\\').to_owned();
        for part in parts.iter().rev() {
            p.push('\\');
            p.push_str(part);
        }
        if p.len() == 2 && p.ends_with(':') {
            p.push('\\');
        }
        p
    }
    /// Root..=id chain, for breadcrumbs.
    pub fn ancestry(&self, id: NodeId) -> Vec<NodeId> {
        let mut v = Vec::new();
        let mut cur = id;
        while cur != NO_NODE {
            v.push(cur);
            cur = self.node(cur).map_or(NO_NODE, |n| n.parent);
        }
        v.reverse();
        v
    }
}

#[derive(Clone, Debug, Default)]
pub struct SpaceProgress {
    pub files: u64,
    pub dirs: u64,
    pub bytes: u64,
    /// Folder being read right now (for the progress line).
    pub current: String,
    /// Used bytes on the volume, to estimate % done (0 when unknown).
    pub expected_bytes: u64,
    /// Sizes of the root's top-level entries found so far (name, bytes), largest first; a live preview.
    pub top: Vec<(String, u64)>,
}

#[derive(Clone, Debug, Default)]
pub struct SpaceState {
    pub scanning: bool,
    /// Folder being / last scanned.
    pub target: Option<String>,
    pub started: Option<Instant>,
    pub progress: SpaceProgress,
    pub tree: Option<std::sync::Arc<SpaceTree>>,
    pub error: Option<String>,
}

// ------------------------------------------------------------------ cleanup

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Safety {
    /// Nothing of value is lost (temp files, caches that rebuild).
    Safe,
    /// The user should look first (Downloads, large files, models).
    Review,
    /// System areas; handled by Windows tools.
    System,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CleanAction {
    /// Empty the Recycle Bin (permanent).
    EmptyRecycleBin,
    /// Permanently delete files older than a day in the item's folders, skipping files in use.
    DeleteOld,
    /// Move the item's folders' contents to the Recycle Bin.
    Recycle,
    /// Only open the folder for the user to review.
    Open,
    /// Launch Windows Disk Cleanup (cleanmgr).
    DiskCleanup,
}

#[derive(Clone, Debug)]
pub struct CleanItem {
    /// Stable id, e.g. "recycle-bin", "temp", "cargo-registry".
    pub id: String,
    pub title: String,
    /// One-line explanation of what this is and what cleaning does.
    pub detail: String,
    pub paths: Vec<String>,
    /// None while still measuring.
    pub size: Option<u64>,
    pub files: u64,
    pub action: CleanAction,
    pub safety: Safety,
    pub needs_admin: bool,
    /// An action is running on this item.
    pub busy: bool,
    /// Outcome of the last action, e.g. "Freed 1.2 GB (14 files in use were skipped)".
    pub result: Option<String>,
    /// The last action succeeded (colours `result`).
    pub result_ok: bool,
}

/// Windows Storage Sense (Settings › System › Storage › Storage Sense).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct StorageSense {
    /// Settings could be read.
    pub available: bool,
    /// Set by policy (organization); read-only.
    pub managed: bool,
    pub enabled: bool,
    /// Days between runs: 1, 7, 30; 0 = when disk space is low.
    pub cadence_days: u32,
    pub delete_temp_files: bool,
    /// Delete Recycle Bin files older than N days; 0 = never.
    pub recycle_bin_days: u32,
    /// Delete Downloads files not opened for N days; 0 = never.
    pub downloads_days: u32,
    /// Make unused OneDrive files online-only after N days; 0 = never.
    pub cloud_days: u32,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct CleanupState {
    pub items: Vec<CleanItem>,
    pub scanning: bool,
    pub sense: StorageSense,
    /// sense has been read at least once (before that the UI shows a loading state).
    pub sense_loaded: bool,
    /// Bytes freed by Glassbox this session.
    pub freed: u64,
    pub updated: Option<Instant>,
}

impl CleanupState {
    pub fn reclaimable(&self) -> u64 {
        self.items.iter().filter(|i| i.safety == Safety::Safe).filter_map(|i| i.size).sum()
    }
}
