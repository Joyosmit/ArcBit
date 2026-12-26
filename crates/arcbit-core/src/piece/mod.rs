//! PieceManager: Rarest-First, Sequential (with First/Last piece boost), Endgame Mode,
//! File Priority mapping, Swarm Availability histogram, and SHA-1 verification.

use crate::metainfo::TorrentMetainfo;
use crate::protocol::{Bitfield, BLOCK_SIZE};
use crate::types::{DownloadOrder, FilePriority};
use rand::seq::SliceRandom;
use serde::{Deserialize, Serialize};
use sha1::{Digest, Sha1};
use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::time::{Duration, Instant};

/// Visual status of a piece (used directly by UI Piece Heatmap).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PieceVisualState {
    Skipped = 0,
    Missing = 1,
    InProgress = 2,
    Verified = 3,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct BlockId {
    pub index: u32,
    pub begin: u32,
    pub length: u32,
}

struct BlockSlot {
    begin: u32,
    length: u32,
    received: bool,
    requested_by: HashMap<SocketAddr, Instant>,
}

struct InProgressPiece {
    data: Vec<u8>,
    blocks: Vec<BlockSlot>,
    received_blocks: usize,
    contributors: HashSet<SocketAddr>,
}

impl InProgressPiece {
    fn new(piece_size: u32) -> Self {
        let mut blocks = Vec::new();
        let mut offset = 0u32;
        while offset < piece_size {
            let len = BLOCK_SIZE.min(piece_size - offset);
            blocks.push(BlockSlot {
                begin: offset,
                length: len,
                received: false,
                requested_by: HashMap::new(),
            });
            offset += len;
        }
        Self {
            data: vec![0u8; piece_size as usize],
            blocks,
            received_blocks: 0,
            contributors: HashSet::new(),
        }
    }
}

#[derive(Debug)]
pub enum BlockSubmitOutcome {
    /// Block accepted; piece still waiting for more blocks.
    /// `cancel_peers` lists other peers who had duplicate requests (Endgame mode).
    InProgress { cancel_peers: Vec<SocketAddr> },
    /// Piece completed and passed SHA-1 verification!
    PieceVerified {
        index: u32,
        data: Vec<u8>,
        cancel_peers: Vec<SocketAddr>,
    },
    /// Piece completed but failed SHA-1 verification; piece has been reset.
    HashMismatch {
        index: u32,
        contributors: Vec<SocketAddr>,
    },
    /// Duplicate or already-verified block ignored.
    Ignored,
}

pub struct PieceManager {
    num_pieces: usize,
    piece_length: u32,
    total_length: u64,
    piece_hashes: Vec<[u8; 20]>,
    verified: Bitfield,
    /// Per-piece effective priority derived from overlapping files (`Skip` if all overlapping files are `Skip`).
    piece_priorities: Vec<FilePriority>,
    /// Indices of first & last pieces of each wanted file (boosted in Sequential `first_last_first` mode).
    first_last_pieces: HashSet<usize>,
    /// Live swarm availability count per piece.
    availability: Vec<u16>,
    /// Active partially-downloaded pieces.
    in_progress: HashMap<usize, InProgressPiece>,
    pub order: DownloadOrder,
    request_timeout: Duration,
}

impl PieceManager {
    pub fn new(meta: &TorrentMetainfo, file_priorities: &[FilePriority], order: DownloadOrder) -> Self {
        let num_pieces = meta.num_pieces();
        let mut mgr = Self {
            num_pieces,
            piece_length: meta.piece_length,
            total_length: meta.total_length,
            piece_hashes: meta.piece_hashes.clone(),
            verified: Bitfield::empty(num_pieces),
            piece_priorities: vec![FilePriority::Normal; num_pieces],
            first_last_pieces: HashSet::new(),
            availability: vec![0u16; num_pieces],
            in_progress: HashMap::new(),
            order,
            request_timeout: Duration::from_secs(15),
        };
        mgr.recompute_priorities(meta, file_priorities);
        mgr
    }

    pub fn set_verified_bitfield(&mut self, bf: Bitfield) {
        if bf.len() == self.num_pieces {
            self.verified = bf;
            self.in_progress.retain(|&idx, _| !self.verified.has(idx));
        }
    }

    pub fn verified_bitfield(&self) -> &Bitfield {
        &self.verified
    }

    pub fn piece_size(&self, index: usize) -> u32 {
        let start = (index as u64) * u64::from(self.piece_length);
        let rem = self.total_length.saturating_sub(start);
        rem.min(u64::from(self.piece_length)) as u32
    }

    /// Recompute per-piece effective priorities from per-file priorities.
    /// A piece is `Skip` ONLY if EVERY file overlapping that piece is `Skip`.
    pub fn recompute_priorities(&mut self, meta: &TorrentMetainfo, file_priorities: &[FilePriority]) {
        self.piece_priorities.fill(FilePriority::Skip);
        self.first_last_pieces.clear();

        if self.num_pieces == 0 {
            return;
        }
        let pl = u64::from(self.piece_length);

        for (file_idx, file) in meta.files.iter().enumerate() {
            let prio = file_priorities
                .get(file_idx)
                .copied()
                .unwrap_or(FilePriority::Normal);
            if prio == FilePriority::Skip || file.length == 0 {
                continue;
            }
            let first_piece = (file.offset / pl) as usize;
            let last_piece = ((file.offset + file.length - 1) / pl) as usize;
            self.first_last_pieces.insert(first_piece);
            self.first_last_pieces.insert(last_piece);
            for p in first_piece..=last_piece.min(self.num_pieces - 1) {
                if prio > self.piece_priorities[p] {
                    self.piece_priorities[p] = prio;
                }
            }
        }
        // Drop in-progress pieces that became skipped
        self.in_progress
            .retain(|&idx, _| self.piece_priorities[idx] != FilePriority::Skip);
    }

    pub fn add_peer_bitfield(&mut self, bf: &Bitfield) {
        for idx in bf.iter_set_indices() {
            if let Some(a) = self.availability.get_mut(idx) {
                *a = a.saturating_add(1);
            }
        }
    }

    pub fn remove_peer_bitfield(&mut self, bf: &Bitfield) {
        for idx in bf.iter_set_indices() {
            if let Some(a) = self.availability.get_mut(idx) {
                *a = a.saturating_sub(1);
            }
        }
    }

    pub fn add_peer_have(&mut self, index: usize) {
        if let Some(a) = self.availability.get_mut(index) {
            *a = a.saturating_add(1);
        }
    }

    pub fn clear_peer_requests(&mut self, peer: SocketAddr) {
        for ip in self.in_progress.values_mut() {
            for b in &mut ip.blocks {
                b.requested_by.remove(&peer);
            }
        }
    }

    /// True if every non-skipped piece is verified.
    pub fn is_wanted_complete(&self) -> bool {
        (0..self.num_pieces).all(|i| {
            self.piece_priorities[i] == FilePriority::Skip || self.verified.has(i)
        })
    }

    pub fn wanted_bytes_done(&self) -> (u64, u64) {
        let mut done = 0u64;
        let mut total = 0u64;
        for i in 0..self.num_pieces {
            if self.piece_priorities[i] == FilePriority::Skip {
                continue;
            }
            let sz = u64::from(self.piece_size(i));
            total += sz;
            if self.verified.has(i) {
                done += sz;
            } else if let Some(ip) = self.in_progress.get(&i) {
                let block_done: u64 = ip
                    .blocks
                    .iter()
                    .filter(|b| b.received)
                    .map(|b| u64::from(b.length))
                    .sum();
                done += block_done;
            }
        }
        (done, total)
    }

    pub fn piece_visual_states(&self) -> Vec<PieceVisualState> {
        (0..self.num_pieces)
            .map(|i| {
                if self.verified.has(i) {
                    PieceVisualState::Verified
                } else if self.piece_priorities[i] == FilePriority::Skip {
                    PieceVisualState::Skipped
                } else if self.in_progress.contains_key(&i) {
                    PieceVisualState::InProgress
                } else {
                    PieceVisualState::Missing
                }
            })
            .collect()
    }

    pub fn availability(&self) -> &[u16] {
        &self.availability
    }

    /// True if a peer has at least one wanted, unverified piece.
    pub fn is_interested_in(&self, peer_bf: &Bitfield) -> bool {
        (0..self.num_pieces).any(|i| {
            self.piece_priorities[i] != FilePriority::Skip
                && !self.verified.has(i)
                && peer_bf.has(i)
        })
    }

    /// Pick up to `max_count` blocks for `peer` using Rarest-First / Sequential / Endgame.
    pub fn pick_blocks_for_peer(
        &mut self,
        peer: SocketAddr,
        peer_bf: &Bitfield,
        max_count: usize,
    ) -> Vec<BlockId> {
        let mut picked = Vec::with_capacity(max_count);
        let now = Instant::now();
        let timeout = self.request_timeout;

        // 1) First finish existing in-progress pieces that this peer has (strict priority).
        let mut in_prog_indices: Vec<usize> = self
            .in_progress
            .keys()
            .copied()
            .filter(|&i| peer_bf.has(i) && !self.verified.has(i))
            .collect();
        in_prog_indices.sort_by_key(|&i| {
            (
                std::cmp::Reverse(self.piece_priorities[i]),
                self.availability[i],
                i,
            )
        });

        for idx in in_prog_indices {
            if picked.len() >= max_count {
                return picked;
            }
            if let Some(ip) = self.in_progress.get_mut(&idx) {
                for slot in &mut ip.blocks {
                    if picked.len() >= max_count {
                        return picked;
                    }
                    if slot.received {
                        continue;
                    }
                    // Expire timed-out requests
                    slot.requested_by
                        .retain(|_, ts| now.duration_since(*ts) < timeout);
                    if slot.requested_by.is_empty() {
                        slot.requested_by.insert(peer, now);
                        picked.push(BlockId {
                            index: idx as u32,
                            begin: slot.begin,
                            length: slot.length,
                        });
                    }
                }
            }
        }

        // 2) Start new pieces according to DownloadOrder & FilePriority.
        if picked.len() < max_count {
            let mut candidates: Vec<usize> = (0..self.num_pieces)
                .filter(|&i| {
                    self.piece_priorities[i] != FilePriority::Skip
                        && !self.verified.has(i)
                        && !self.in_progress.contains_key(&i)
                        && peer_bf.has(i)
                })
                .collect();

            match self.order {
                DownloadOrder::Sequential { first_last_first } => {
                    candidates.sort_by_key(|&i| {
                        let fl_boost = if first_last_first && self.first_last_pieces.contains(&i) {
                            0u8
                        } else {
                            1u8
                        };
                        (std::cmp::Reverse(self.piece_priorities[i]), fl_boost, i)
                    });
                }
                DownloadOrder::RarestFirst => {
                    // Randomize first 4 pieces for fast bootstrap before full availability settles
                    if self.verified.count_ones() < 4 {
                        let mut rng = rand::rng();
                        candidates.shuffle(&mut rng);
                        candidates.sort_by_key(|&i| std::cmp::Reverse(self.piece_priorities[i]));
                    } else {
                        let mut rng = rand::rng();
                        candidates.shuffle(&mut rng);
                        candidates.sort_by_key(|&i| {
                            (
                                std::cmp::Reverse(self.piece_priorities[i]),
                                self.availability[i],
                            )
                        });
                    }
                }
            }

            for idx in candidates {
                if picked.len() >= max_count {
                    return picked;
                }
                let psize = self.piece_size(idx);
                let ip = self
                    .in_progress
                    .entry(idx)
                    .or_insert_with(|| InProgressPiece::new(psize));
                for slot in &mut ip.blocks {
                    if picked.len() >= max_count {
                        return picked;
                    }
                    if !slot.received && slot.requested_by.is_empty() {
                        slot.requested_by.insert(peer, now);
                        picked.push(BlockId {
                            index: idx as u32,
                            begin: slot.begin,
                            length: slot.length,
                        });
                    }
                }
            }
        }

        // 3) Endgame Mode: if no unrequested blocks remain across all wanted pieces,
        //    duplicate in-flight block requests to this peer (if it hasn't already been asked).
        if picked.is_empty() && self.is_in_endgame() {
            for (&idx, ip) in &mut self.in_progress {
                if !peer_bf.has(idx) {
                    continue;
                }
                for slot in &mut ip.blocks {
                    if picked.len() >= max_count {
                        return picked;
                    }
                    if !slot.received && !slot.requested_by.contains_key(&peer) {
                        slot.requested_by.insert(peer, now);
                        picked.push(BlockId {
                            index: idx as u32,
                            begin: slot.begin,
                            length: slot.length,
                        });
                    }
                }
            }
        }

        picked
    }

    fn is_in_endgame(&self) -> bool {
        // Endgame when no untouched wanted pieces remain and all in-progress blocks are requested
        let has_unstarted = (0..self.num_pieces).any(|i| {
            self.piece_priorities[i] != FilePriority::Skip
                && !self.verified.has(i)
                && !self.in_progress.contains_key(&i)
        });
        if has_unstarted {
            return false;
        }
        !self.in_progress.is_empty()
            && self.in_progress.values().all(|ip| {
                ip.blocks
                    .iter()
                    .all(|b| b.received || !b.requested_by.is_empty())
            })
    }

    /// Submit a received block from `peer`. Verifies SHA-1 automatically when piece completes.
    pub fn submit_block(
        &mut self,
        peer: SocketAddr,
        index: u32,
        begin: u32,
        block: &[u8],
    ) -> BlockSubmitOutcome {
        let idx = index as usize;
        if idx >= self.num_pieces || self.verified.has(idx) {
            return BlockSubmitOutcome::Ignored;
        }
        let Some(ip) = self.in_progress.get_mut(&idx) else {
            return BlockSubmitOutcome::Ignored;
        };
        let Some(slot) = ip.blocks.iter_mut().find(|b| b.begin == begin) else {
            return BlockSubmitOutcome::Ignored;
        };
        if slot.received || block.len() != slot.length as usize {
            return BlockSubmitOutcome::Ignored;
        }

        let start = begin as usize;
        let end = start + block.len();
        ip.data[start..end].copy_from_slice(block);
        slot.received = true;
        ip.received_blocks += 1;
        ip.contributors.insert(peer);

        let cancel_peers: Vec<SocketAddr> = slot
            .requested_by
            .keys()
            .copied()
            .filter(|&p| p != peer)
            .collect();
        slot.requested_by.clear();

        if ip.received_blocks < ip.blocks.len() {
            return BlockSubmitOutcome::InProgress { cancel_peers };
        }

        // All blocks received -> verify SHA-1
        let finished = self.in_progress.remove(&idx).unwrap();
        let digest = Sha1::digest(&finished.data);
        if digest.as_slice() == self.piece_hashes[idx].as_slice() {
            self.verified.set(idx);
            BlockSubmitOutcome::PieceVerified {
                index,
                data: finished.data,
                cancel_peers,
            }
        } else {
            BlockSubmitOutcome::HashMismatch {
                index,
                contributors: finished.contributors.into_iter().collect(),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::metainfo::build_torrent_from_path;
    use tempfile::tempdir;

    #[test]
    fn sequential_first_last_and_endgame_work() {
        let dir = tempdir().unwrap();
        let file = dir.path().join("video.mp4");
        let content = vec![0x42u8; 32_768 * 4]; // 4 pieces of 32 KiB
        std::fs::write(&file, &content).unwrap();

        let (_, meta) = build_torrent_from_path(&file, 32_768, vec![], false).unwrap();
        let mut pm = PieceManager::new(
            &meta,
            &[FilePriority::Normal],
            DownloadOrder::Sequential {
                first_last_first: true,
            },
        );
        let peer1: SocketAddr = "127.0.0.1:5001".parse().unwrap();
        let peer2: SocketAddr = "127.0.0.1:5002".parse().unwrap();
        let full_bf = Bitfield::full(4);

        // First pick should grab piece 0 (2 blocks of 16 KiB)
        let b1 = pm.pick_blocks_for_peer(peer1, &full_bf, 2);
        assert_eq!(b1.len(), 2);
        assert_eq!(b1[0].index, 0);

        // Next pick should prioritize last piece (piece 3) because first_last_first=true!
        let b2 = pm.pick_blocks_for_peer(peer1, &full_bf, 2);
        assert_eq!(b2[0].index, 3);

        // Request remaining pieces (1 and 2) so all blocks are in-flight -> Endgame triggers for peer2!
        let _ = pm.pick_blocks_for_peer(peer1, &full_bf, 4);
        let endgame_picks = pm.pick_blocks_for_peer(peer2, &full_bf, 2);
        assert!(!endgame_picks.is_empty());

        // Submitting block from peer1 should emit cancel for peer2 if it matched an endgame block
        let eg_block = endgame_picks[0];
        let outcome = pm.submit_block(
            peer1,
            eg_block.index,
            eg_block.begin,
            &vec![0x42u8; eg_block.length as usize],
        );
        match outcome {
            BlockSubmitOutcome::InProgress { cancel_peers } => {
                assert_eq!(cancel_peers, vec![peer2]);
            }
            _ => panic!("expected InProgress with cancel_peers"),
        }
    }
}
