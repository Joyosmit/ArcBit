//! Async multi-file `DiskManager` with `.arcbit.parts` boundary sidecar for skipped files.

use crate::metainfo::{FileEntry, TorrentMetainfo};
use crate::protocol::Bitfield;
use crate::types::{ArcBitError, FilePriority, InfoHash, Result};
use sha1::{Digest, Sha1};
use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// Maps a piece byte range onto a concrete file slice.
#[derive(Debug, Clone)]
struct FileSlice {
    file_idx: usize,
    file_offset: u64,
    buf_offset: usize,
    len: usize,
}

/// Manages disk reads/writes for a single torrent across 1..N files.
///
/// When a piece spans a boundary between a wanted file and a `Skip` file, the skipped file's
/// bytes are stored in a lightweight `.arcbit.parts.<short_hex>` sidecar file rather than
/// creating the unwanted file on disk, preserving full SHA-1 verification and seeding!
#[derive(Clone)]
pub struct DiskManager {
    inner: Arc<DiskInner>,
}

impl std::fmt::Debug for DiskManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DiskManager")
            .field("save_dir", &self.inner.save_dir)
            .finish()
    }
}

struct DiskInner {
    info_hash: InfoHash,
    save_dir: PathBuf,
    piece_length: u32,
    total_length: u64,
    piece_hashes: Vec<[u8; 20]>,
    files: Vec<FileEntry>,
    priorities: Mutex<Vec<FilePriority>>,
    /// Sidecar storage for boundary slices belonging to skipped files: `(file_idx, file_offset) -> sidecar_offset`.
    partfile: Mutex<PartFileState>,
}

struct PartFileState {
    path: PathBuf,
    /// Map `(piece_index, slice_start_in_piece)` -> offset inside partfile.
    index: HashMap<(u32, usize), u64>,
    next_offset: u64,
}

impl DiskManager {
    pub fn new(
        meta: &TorrentMetainfo,
        save_dir: PathBuf,
        priorities: Vec<FilePriority>,
    ) -> Self {
        let part_path = save_dir.join(format!(".arcbit.parts.{}", meta.info_hash.short_hex()));
        let prios = if priorities.len() == meta.files.len() {
            priorities
        } else {
            vec![FilePriority::Normal; meta.files.len()]
        };
        Self {
            inner: Arc::new(DiskInner {
                info_hash: meta.info_hash,
                save_dir,
                piece_length: meta.piece_length,
                total_length: meta.total_length,
                piece_hashes: meta.piece_hashes.clone(),
                files: meta.files.clone(),
                priorities: Mutex::new(prios),
                partfile: Mutex::new(PartFileState {
                    path: part_path,
                    index: HashMap::new(),
                    next_offset: 0,
                }),
            }),
        }
    }

    pub fn save_dir(&self) -> &Path {
        &self.inner.save_dir
    }

    pub fn update_priorities(&self, priorities: Vec<FilePriority>) {
        if priorities.len() == self.inner.files.len() {
            if let Ok(mut guard) = self.inner.priorities.lock() {
                *guard = priorities;
            }
        }
    }

    pub fn piece_size(&self, index: u32) -> usize {
        let start = u64::from(index) * u64::from(self.inner.piece_length);
        let rem = self.inner.total_length.saturating_sub(start);
        rem.min(u64::from(self.inner.piece_length)) as usize
    }

    /// Write a fully verified piece to disk asynchronously via `spawn_blocking`.
    pub async fn write_piece(&self, piece_index: u32, data: Vec<u8>) -> Result<()> {
        let inner = self.inner.clone();
        tokio::task::spawn_blocking(move || inner.write_piece_sync(piece_index, &data))
            .await
            .map_err(|e| ArcBitError::Storage(format!("disk task join error: {e}")))?
    }

    /// Read a block `(piece_index, begin, length)` from disk for seeding/uploading.
    pub async fn read_block(&self, piece_index: u32, begin: u32, length: u32) -> Result<Vec<u8>> {
        let inner = self.inner.clone();
        tokio::task::spawn_blocking(move || inner.read_range_sync(piece_index, begin, length))
            .await
            .map_err(|e| ArcBitError::Storage(format!("disk task join error: {e}")))?
    }

    /// Hash-verify all existing files on disk and return the verified `Bitfield`.
    pub async fn verify_existing_data<F>(&self, on_progress: F) -> Result<Bitfield>
    where
        F: Fn(u8) + Send + 'static,
    {
        let inner = self.inner.clone();
        tokio::task::spawn_blocking(move || inner.verify_existing_sync(on_progress))
            .await
            .map_err(|e| ArcBitError::Storage(format!("disk verify join error: {e}")))?
    }

    /// Delete downloaded files and sidecar partfile from disk.
    pub async fn delete_all_files(&self) -> Result<()> {
        let inner = self.inner.clone();
        tokio::task::spawn_blocking(move || {
            for f in &inner.files {
                let full = inner.save_dir.join(&f.path);
                if full.exists() {
                    let _ = fs::remove_file(&full);
                }
            }
            if let Ok(pf) = inner.partfile.lock() {
                if pf.path.exists() {
                    let _ = fs::remove_file(&pf.path);
                }
            }
            // Attempt to clean up empty root folder for multi-file torrents
            if inner.files.len() > 1 {
                if let Some(first) = inner.files.first() {
                    if let Some(top) = first.path.components().next() {
                        let root = inner.save_dir.join(top);
                        let _ = fs::remove_dir_all(&root);
                    }
                }
            }
            Ok(())
        })
        .await
        .map_err(|e| ArcBitError::Storage(format!("delete join error: {e}")))?
    }

    /// Compute verified bytes per file from the current verified `Bitfield`.
    pub fn file_verified_bytes(&self, verified: &Bitfield) -> Vec<u64> {
        let pl = u64::from(self.inner.piece_length);
        self.inner
            .files
            .iter()
            .map(|file| {
                if file.length == 0 {
                    return 0;
                }
                let start = file.offset;
                let end = file.offset + file.length;
                let first_piece = (start / pl) as usize;
                let last_piece = ((end - 1) / pl) as usize;
                let mut done = 0u64;
                for p in first_piece..=last_piece.min(verified.len().saturating_sub(1)) {
                    if verified.has(p) {
                        let p_start = (p as u64) * pl;
                        let p_end = (p_start + pl).min(self.inner.total_length);
                        let overlap_start = start.max(p_start);
                        let overlap_end = end.min(p_end);
                        if overlap_end > overlap_start {
                            done += overlap_end - overlap_start;
                        }
                    }
                }
                done
            })
            .collect()
    }
}

impl DiskInner {
    fn map_range(&self, global_offset: u64, len: usize) -> Vec<FileSlice> {
        let mut slices = Vec::new();
        let mut cur_global = global_offset;
        let mut buf_offset = 0usize;
        let mut remaining = len;

        for (idx, file) in self.files.iter().enumerate() {
            if remaining == 0 {
                break;
            }
            let file_end = file.offset + file.length;
            if cur_global >= file_end {
                continue;
            }
            if cur_global < file.offset {
                break;
            }
            let file_offset = cur_global - file.offset;
            let avail = (file.length - file_offset) as usize;
            let take = remaining.min(avail);
            if take > 0 {
                slices.push(FileSlice {
                    file_idx: idx,
                    file_offset,
                    buf_offset,
                    len: take,
                });
                cur_global += take as u64;
                buf_offset += take;
                remaining -= take;
            }
        }
        slices
    }

    fn write_piece_sync(&self, piece_index: u32, data: &[u8]) -> Result<()> {
        let global_offset = u64::from(piece_index) * u64::from(self.piece_length);
        let slices = self.map_range(global_offset, data.len());
        let prios = self.priorities.lock().unwrap().clone();

        fs::create_dir_all(&self.save_dir)?;

        for slice in slices {
            let chunk = &data[slice.buf_offset..slice.buf_offset + slice.len];
            let is_skipped = prios
                .get(slice.file_idx)
                .copied()
                .unwrap_or(FilePriority::Normal)
                == FilePriority::Skip;

            if is_skipped {
                // Store boundary skipped slice in sidecar partfile so we NEVER create the skipped file!
                let mut pf = self.partfile.lock().unwrap();
                let mut file = OpenOptions::new()
                    .create(true)
                    .truncate(false)
                    .read(true)
                    .write(true)
                    .open(&pf.path)?;
                let key = (piece_index, slice.buf_offset);
                let pf_off = if let Some(&existing) = pf.index.get(&key) {
                    existing
                } else {
                    let off = pf.next_offset;
                    pf.next_offset += slice.len as u64;
                    pf.index.insert(key, off);
                    off
                };
                file.seek(SeekFrom::Start(pf_off))?;
                file.write_all(chunk)?;
            } else {
                let target = self.save_dir.join(&self.files[slice.file_idx].path);
                if let Some(parent) = target.parent() {
                    fs::create_dir_all(parent)?;
                }
                let mut file = OpenOptions::new()
                    .create(true)
                    .truncate(false)
                    .read(true)
                    .write(true)
                    .open(&target)?;
                file.seek(SeekFrom::Start(slice.file_offset))?;
                file.write_all(chunk)?;
            }
        }
        let _ = self.info_hash;
        Ok(())
    }

    fn read_range_sync(&self, piece_index: u32, begin: u32, length: u32) -> Result<Vec<u8>> {
        let global_offset =
            u64::from(piece_index) * u64::from(self.piece_length) + u64::from(begin);
        let len = length as usize;
        let slices = self.map_range(global_offset, len);
        let mut out = vec![0u8; len];

        for slice in slices {
            let target = self.save_dir.join(&self.files[slice.file_idx].path);
            let dst = &mut out[slice.buf_offset..slice.buf_offset + slice.len];
            if target.exists() {
                let mut f = File::open(&target)?;
                f.seek(SeekFrom::Start(slice.file_offset))?;
                f.read_exact(dst)?;
            } else {
                // Check sidecar partfile for skipped boundary slice
                let pf = self.partfile.lock().unwrap();
                let piece_slice_start = (begin as usize) + slice.buf_offset;
                if let Some(&pf_off) = pf.index.get(&(piece_index, piece_slice_start)) {
                    let mut f = File::open(&pf.path)?;
                    f.seek(SeekFrom::Start(pf_off))?;
                    f.read_exact(dst)?;
                } else {
                    return Err(ArcBitError::Storage(format!(
                        "missing file or partfile slice for piece {piece_index}"
                    )));
                }
            }
        }
        Ok(out)
    }

    fn verify_existing_sync<F: Fn(u8)>(&self, on_progress: F) -> Result<Bitfield> {
        let num_pieces = self.piece_hashes.len();
        let mut bf = Bitfield::empty(num_pieces);
        if num_pieces == 0 {
            on_progress(100);
            return Ok(bf);
        }

        let mut last_pct = 255u8;
        for idx in 0..num_pieces {
            let start = (idx as u64) * u64::from(self.piece_length);
            let psize = self
                .total_length
                .saturating_sub(start)
                .min(u64::from(self.piece_length)) as u32;
            if let Ok(data) = self.read_range_sync(idx as u32, 0, psize) {
                let digest = Sha1::digest(&data);
                if digest.as_slice() == self.piece_hashes[idx].as_slice() {
                    bf.set(idx);
                }
            }
            let pct = (((idx + 1) * 100) / num_pieces) as u8;
            if pct != last_pct {
                last_pct = pct;
                on_progress(pct);
            }
        }
        Ok(bf)
    }
}
