//! Nested write transactions. The module corresponds to these parts of
//! `mdb.c`:
//!
//! * `mdb_txn_begin` with a parent (line 2912),
//! * the nested branch of `mdb_txn_commit` (line 3594),
//! * `mdb_txn_end` for a child (line 3064),
//! * `mdb_cursor_shadow` (line 2622),
//! * `mdb_cursors_close` (line 2665).
//!
//! A child sees everything its parent did, and its own changes. When it
//! commits, its changes become the parent's. When it aborts, they vanish.
//! A nested commit writes nothing to the data file. The exception is
//! pages that a transaction spills, see `super::spill`.
//!
//! # How the state moves
//!
//! In C the child points at its parent (`mt_parent`), and the parent may
//! not be used until the child ends (`MDB_TXN_HAS_CHILD`). Here the child
//! borrows the parent mutably, which enforces the same rule at compile
//! time. The child takes the state of the parent with it for its
//! lifetime:
//!
//! * **Pages.** The dirty and spilled pages of the parent become the
//!   first ancestor [`Layer`] of the child. Reads walk the child's own
//!   pages, then the layers (`mdb_page_get`). A write to a page that is
//!   dirty in an ancestor first copies the page into the dirty list of
//!   the child, under the same page number (`mdb_page_touch`). The spare
//!   page buffers (`me_dpages`) go to the dirty list of the child too.
//! * **Cursors.** The cursor arena of the parent moves to the child. The
//!   page moves, splits and merges of the child therefore keep the
//!   cursors of the parent up to date, as C's fixup loops do on the
//!   shadowed cursors. A copy of their state (`mc_backup`) is kept, to
//!   restore them if the child aborts.
//! * **Copied state.** These are copied: the DB table, `mt_next_pgno`,
//!   `mt_dirty_room`, the flags, the count of allocations
//!   (`TxnCore::walk_limit`) and the reclaimed free pages. C saves the
//!   reclaimed free pages (`me_pghead`) in its `MDB_ntxn`. The child
//!   starts with an empty free list and no loose pages.
//!
//! When the child ends, everything goes back.
//!
//! **A commit merges:**
//!
//! * The free list is appended to the parent's.
//! * The dirty pages of the child replace the parent's, and leave the
//!   spill list of the parent.
//! * Pages that the child spilled leave the dirty list of the parent and
//!   join its spill list.
//! * Loose pages are appended.
//! * The DB table, the next page number, the allocation count, the dirty
//!   room, the flags and the free-page state replace the parent's. The
//!   `DB_NEW` marks of the parent are kept.
//!
//! **An abort** restores the cursors of the parent. It closes the handles
//! of databases that the child created (`mdb_dbis_update`). It also
//! closes the handles of databases that do not exist in the state of the
//! parent (`RwTxn::close_vanished_handles`, KNOWN_C_BUGS.md row 19).
//!
//! # A leaked child
//!
//! A child leaked with `mem::forget` never gives the state back. Its
//! parent keeps `TXN_HAS_CHILD`, so the parent refuses every operation
//! and cannot commit. If the parent is nested itself, ending it passes
//! that on to its own parent, and so on up to the top-level transaction.
//! That transaction can then only abort.

use std::sync::Arc;

use crate::consts::*;
use crate::core::dbi::{name_id, TxnDb, DB_NEW, DB_VALID};
use crate::core::dirty::{DirtyPages, Layer, SpillSet};
use crate::core::txn::TxnCore;
use crate::core::txn_rw::{RwTxn, WriteState, TXN_ERROR, TXN_FINISHED, TXN_HAS_CHILD};
use crate::core::wcursor::Slot;
use crate::error::{MdbError, Result};
use crate::idl::Idl;

/// The parent link of a nested transaction.
pub(crate) struct Nested<'p> {
    /// The parent (`mt_parent`), borrowed for the child's whole life.
    parent: &'p mut (dyn NestedParent + 'p),
    /// The cursors of the parent as they were when the child began. In C
    /// this is the `mc_backup` of every shadowed cursor.
    cursor_backup: Vec<(usize, Slot)>,
}

/// How a nested transaction ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum End {
    /// Successful `mdb_txn_commit`: merge into the parent.
    Commit,
    /// `mdb_txn_abort`: discard.
    Abort,
    /// `mdb_txn_commit` of a failed child: discard. The parent fails too
    /// (`parent->mt_flags |= MDB_TXN_ERROR`).
    Failed,
}

/// The parts of a parent transaction that a child takes over and gives
/// back. It is used as a trait object, because the type of the child
/// cannot name the lifetime of the parent.
pub(crate) trait NestedParent {
    fn parts(&mut self) -> ParentParts<'_>;
}

/// Mutable access to a parent transaction's state.
pub(crate) struct ParentParts<'a> {
    dirty: &'a mut DirtyPages,
    spilled: &'a mut SpillSet,
    parents: &'a mut Vec<Layer>,
    dbs: &'a mut Vec<TxnDb>,
    next_pgno: &'a mut u64,
    allocations: &'a mut u64,
    w: &'a mut WriteState,
}

impl NestedParent for RwTxn<'_> {
    fn parts(&mut self) -> ParentParts<'_> {
        ParentParts {
            dirty: &mut self.core.dirty,
            spilled: &mut self.core.spilled,
            parents: &mut self.core.parents,
            dbs: self.core.dbs.get_mut(),
            next_pgno: &mut self.core.next_pgno,
            allocations: &mut self.core.allocations,
            w: &mut self.w,
        }
    }
}

impl<'env> RwTxn<'env> {
    /// `mdb_txn_begin(env, parent, 0)`: begin a transaction nested in this
    /// one.
    ///
    /// The child sees all changes of this transaction. Its own changes
    /// become part of this transaction when it [commits](RwTxn::commit).
    /// They are discarded when it aborts or is dropped. The parent cannot
    /// be used while the child exists, because it is borrowed. The same
    /// holds for the [`RwCursor`](crate::core::RwCursor)s of the parent.
    ///
    /// Children can be nested further.
    ///
    /// # Cursors
    ///
    /// Handle-based cursors ([`CursorId`](crate::core::CursorId)) behave
    /// as C's cursors do across `mdb_txn_begin` with a parent:
    ///
    /// * The handles of the parent and of further ancestors can be used
    ///   through the child, with all of `cursor_get`, `cursor_put`,
    ///   `cursor_del`, `cursor_count`, …. They then work on the data of
    ///   the child.
    /// * The changes of the child move them along, as they move the
    ///   child's own cursors.
    /// * When the child commits, they keep the position they have then.
    /// * When the child aborts, they are restored to the position they
    ///   had when it began (`mc_backup`).
    /// * [`RwTxn::close_cursor`] on such a handle in the child does
    ///   nothing.
    ///
    /// Cursors opened in the child are closed when it ends. Their handles
    /// become invalid, and using one returns `EINVAL`.
    ///
    /// # Errors
    ///
    /// Returns `MdbError::BadTxn` if this transaction has failed.
    ///
    /// Returns `MdbError::BadTxn` in an environment opened with
    /// [`WRITE_MAP`](crate::EnvironmentFlags::WRITE_MAP) too. C refuses
    /// nested transactions there. `lmdb.h` says "Incompatible with nested
    /// transactions". 0.9's `mdb_txn_begin` returns `MDB_BAD_TXN`, and
    /// 1.0's returns `EINVAL`. So a program that uses the flag behaves as
    /// it would with C, although this implementation does not use a
    /// writable map. The refusal changes nothing, and this transaction
    /// stays usable.
    ///
    /// # A leaked child
    ///
    /// The child takes the state of this transaction, and that of its
    /// ancestors, until it ends. If the child is leaked with `mem::forget`
    /// instead, that state is lost. This transaction and every ancestor
    /// then fail every operation, and their commit, with
    /// `MdbError::BadTxn`. They can only be aborted, so none of their
    /// changes are written.
    pub fn begin_nested_txn(&mut self) -> Result<RwTxn<'_>> {
        // C ORs the environment's MDB_WRITEMAP into every transaction's
        // flags and refuses a child for it as for a blocked parent. The
        // flag cannot change while the environment is open.
        if self.core.env.raw_flags() & MDB_WRITEMAP != 0 {
            return Err(MdbError::BadTxn.into());
        }
        self.check_usable()?;
        let depth = self.w.cursors.depth() + 1;

        // Copy parent's mt_dbflags, but clear DB_NEW.
        let dbs: Vec<TxnDb> = self
            .core
            .dbs
            .get_mut()
            .iter()
            .map(|e| TxnDb {
                state: e.state & !DB_NEW,
                ..*e
            })
            .collect();
        let mut core = TxnCore::new(self.core.env, dbs);
        core.map = Arc::clone(&self.core.map);
        core.txnid = self.core.txnid;
        core.next_pgno = self.core.next_pgno;
        core.allocations = self.core.allocations;
        let mut layer = Layer {
            dirty: std::mem::take(&mut self.core.dirty),
            spilled: std::mem::take(&mut self.core.spilled),
        };
        // The child allocates from the parent's spare buffers.
        core.dirty.give_pool(layer.dirty.take_pool());
        core.parents = std::iter::once(layer)
            .chain(std::mem::take(&mut self.core.parents))
            .collect();

        // mdb_cursor_shadow: the child tracks the parent's cursors.
        let mut cursors = std::mem::take(&mut self.w.cursors);
        let cursor_backup = cursors.backup();
        cursors.set_depth(depth);

        let w = WriteState {
            flags: self.w.flags,
            free_pgs: Idl::new(),
            loose: Vec::new(),
            dirty_room: self.w.dirty_room,
            // The child works on a copy of the reclaimed pages. The
            // parent's stay as they are, in case the child aborts.
            pghead: self.w.pghead.clone(),
            pglast: self.w.pglast,
            pg_oldest: self.w.pg_oldest,
            pbuf_pad: self.w.pbuf_pad,
            cursors,
            base_main: None,
            base_mapsize: self.w.base_mapsize,
            split_from: None,
            dropped: Vec::new(),
            scratch: std::mem::take(&mut self.w.scratch),
            flush: Vec::new(),
        };
        self.w.flags |= TXN_HAS_CHILD;
        Ok(RwTxn::from_parts(
            core,
            w,
            Nested {
                parent: self,
                cursor_backup,
            },
        ))
    }

    /// `true` for a nested transaction (`mt_parent != NULL`).
    pub(crate) fn has_parent(&self) -> bool {
        self.nested.is_some()
    }

    /// Ends a nested transaction. Its state is merged into the parent or
    /// discarded, see "How the state moves" in the module documentation.
    pub(crate) fn end_nested(&mut self, how: End) {
        let Some(nested) = self.nested.take() else {
            return;
        };
        if self.w.flags & TXN_HAS_CHILD != 0 {
            // A nested transaction of this one was leaked (`mem::forget`).
            // It took the pages and cursors of this transaction. With the
            // layers it also took those of every ancestor. So nothing can
            // be merged into the parent or given back to it, whether this
            // is a commit or an abort.
            //
            // The parent keeps `TXN_HAS_CHILD`. It stays blocked and passes
            // this on when it ends, up to the top-level transaction. That
            // one can only abort. Its abort closes the handles of the
            // databases created below it (`RwTxn::end`).
            self.w.flags = TXN_FINISHED;
            return;
        }
        let Nested {
            parent,
            cursor_backup,
        } = nested;
        let p = parent.parts();
        if how != End::Commit {
            // Reads now see the parent's state, so drop our own pages
            // first.
            self.core.dirty.clear();
            self.core.spilled.clear();
            let main = p.dbs[MAIN_DBI as usize].db;
            self.close_vanished_handles(main, Some(p.dbs.as_slice()));
        }

        // The parent's pages come back.
        let mut layers = std::mem::take(&mut self.core.parents).into_iter();
        let mine = layers.next().unwrap_or_default();
        *p.parents = layers.collect();
        let mut p_dirty = mine.dirty;
        let mut p_spilled = mine.spilled;
        // The spare buffers go back first, so that the pages the parent
        // drops below are recycled.
        p_dirty.give_pool(self.core.dirty.take_pool());

        let mut cursors = std::mem::take(&mut self.w.cursors);
        let depth = cursors.depth();
        // Only the parent's cursors survive the child.
        cursors.release_owned(depth);

        if how == End::Commit {
            // Append our free list to parent's.
            p.w.free_pgs.append_list(&self.w.free_pgs);
            *p.next_pgno = self.core.next_pgno;
            *p.allocations = self.core.allocations;
            p.w.flags = self.w.flags;

            // Update parent's DB table, preserving parent's DB_NEW status.
            let child_dbs = self.core.dbs.get_mut();
            for (i, (pe, ce)) in p.dbs.iter_mut().zip(child_dbs.iter()).enumerate() {
                let keep_new = if i < CORE_DBS as usize {
                    0
                } else {
                    pe.state & DB_NEW
                };
                *pe = *ce;
                pe.state |= keep_new;
            }

            let child_dirty = std::mem::take(&mut self.core.dirty);
            let child_spilled = std::mem::take(&mut self.core.spilled);
            // Remove anything in our dirty list from parent's spill list.
            if !p_spilled.is_empty() {
                for pgno in child_dirty.pgnos() {
                    p_spilled.remove(&pgno);
                }
            }
            // Remove anything in our spill list from parent's dirty list.
            // Our newer version is on disk.
            if !child_spilled.is_empty() {
                p_dirty.retain(|pgno, _| !child_spilled.contains(&pgno));
            }
            // Merge our dirty list with parent's.
            p_dirty.merge(child_dirty);
            p.w.dirty_room = self.w.dirty_room;
            p_spilled.extend(child_spilled);

            // Append our loose page list to parent's. C's list is popped
            // from its head, and ours from the end of the vector. So the
            // child's pages come after the parent's in C's order.
            let mut loose = std::mem::take(&mut self.w.loose);
            loose.append(&mut p.w.loose);
            p.w.loose = loose;

            // The child's reclaimed-page state replaces the parent's.
            p.w.pghead = self.w.pghead.take();
            p.w.pglast = self.w.pglast;
            p.w.dropped.append(&mut self.w.dropped);
        } else {
            // Close the handles of databases created in this child.
            let registry = &self.core.env.dbis;
            let child_dbs = self.core.dbs.get_mut();
            for (i, e) in child_dbs.iter().enumerate().skip(CORE_DBS as usize) {
                if e.state & DB_NEW != 0 {
                    registry.finish_new(i, false, e.db.flags);
                }
            }
            // Reopen the handles that the child closed with drop_db,
            // because the drop is undone. C would leave the parent unable
            // to commit its changes to that DB (KNOWN_C_BUGS.md row 20).
            for (i, mut slot, _) in std::mem::take(&mut self.w.dropped) {
                let pe = &mut p.dbs[i];
                // Only a handle of the database that the parent has a view
                // of. That is the first drop of that name. Later drops are
                // of databases that the child created again.
                let same = slot.name.as_deref().map(name_id) == Some(pe.name_id);
                if pe.state & DB_VALID == 0 || !same {
                    continue;
                }
                slot.valid = pe.state & DB_NEW == 0;
                if let Some(seq) = registry.reopen(i, slot) {
                    pe.seq = seq;
                }
            }
            for (i, (pe, ce)) in p.dbs.iter_mut().zip(child_dbs.iter()).enumerate() {
                if pe.state == 0 {
                    continue;
                }
                let seq = registry.seq_of(i);
                if pe.state & DB_VALID != 0
                    && pe.seq != seq
                    && registry
                        .name_of(i)
                        .is_some_and(|n| name_id(&n) == pe.name_id)
                {
                    // The child opened the parent's database again in a
                    // new generation of the slot, for example after
                    // dropping it. The handle stays usable, as in C. There
                    // the child bumped the sequence number in the
                    // `mt_dbiseqs` of its parent.
                    pe.seq = seq;
                } else if ce.state != 0 && ce.seq == pe.seq {
                    // Comparators set during the child are
                    // environment-wide in C, because `mdb_set_compare`
                    // writes `me_dbxs`. They survive the abort.
                    pe.key_cmp = ce.key_cmp;
                    pe.dup_cmp = ce.dup_cmp;
                }
            }
            cursors.restore(cursor_backup);
            if how == End::Failed {
                p.w.flags |= TXN_ERROR;
            }
        }
        p.w.scratch = std::mem::take(&mut self.w.scratch);
        // In C, me_pgoldest lives in the environment. So the child's view
        // of the oldest reader stays.
        p.w.pg_oldest = self.w.pg_oldest;
        p.w.pbuf_pad = self.w.pbuf_pad;
        p.w.flags &= !TXN_HAS_CHILD;
        cursors.set_depth(depth - 1);
        p.w.cursors = cursors;
        *p.dirty = p_dirty;
        *p.spilled = p_spilled;

        self.core.dirty.clear();
        self.core.spilled.clear();
        self.w.free_pgs.clear();
        self.w.loose.clear();
        self.w.pghead = None;
        self.w.flags = TXN_FINISHED;
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use crate::core::audit::audit;
    use crate::core::{Environment, RwTxn, Transaction};
    use crate::flags::{DatabaseFlags, EnvironmentFlags, WriteFlags};

    type Model = BTreeMap<Vec<u8>, Vec<u8>>;

    struct Rng(u64);
    impl Rng {
        fn below(&mut self, n: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 % n as u64) as usize
        }
    }

    fn step(
        txn: &mut RwTxn<'_>,
        rng: &mut Rng,
        m: &mut Model,
        depth: usize,
        log: &mut Vec<String>,
    ) {
        for _ in 0..1 + rng.below(6) {
            let s = txn
                .create_db(Some("scratch"), DatabaseFlags::CREATE)
                .unwrap();
            match rng.below(6) {
                0 => {
                    log.push(format!("{depth}: drop"));
                    txn.drop_db(s).unwrap();
                    m.clear();
                }
                1 if depth < 3 => {
                    log.push(format!("{depth}: nb"));
                    let mut c = txn.begin_nested_txn().unwrap();
                    let mut m2 = m.clone();
                    step(&mut c, rng, &mut m2, depth + 1, log);
                    if rng.below(2) == 0 {
                        log.push(format!("{depth}: na"));
                        c.abort();
                    } else {
                        log.push(format!("{depth}: nc"));
                        c.commit().unwrap();
                        *m = m2;
                    }
                }
                _ => {
                    let n = rng.below(40);
                    log.push(format!("{depth}: fill {n}"));
                    for _ in 0..n {
                        let k = format!("s{:03}", rng.below(300)).into_bytes();
                        let v = vec![rng.below(250) as u8; 1 + rng.below(3000)];
                        txn.put(s, &k, &v, WriteFlags::empty()).unwrap();
                        m.insert(k, v);
                    }
                }
            }
            // The view of the handle must match the model at every step.
            let s = txn
                .create_db(Some("scratch"), DatabaseFlags::CREATE)
                .unwrap();
            let got: Model = {
                let mut c = txn.cursor(s).unwrap();
                let mut out = Model::new();
                while let Some((k, v)) = c.next().unwrap() {
                    out.insert(k.to_vec(), v.to_vec());
                }
                out
            };
            assert!(
                got == *m,
                "scratch differs at depth {depth}:\n{}",
                log.join("\n")
            );
        }
    }

    /// Dropping, re-creating and filling a database across nested
    /// transactions that commit or abort keeps the handle usable, the data
    /// right and every page accounted for.
    #[test]
    fn drops_across_nested_transactions() {
        for seed in 1..200u64 {
            let dir = tempfile::tempdir().unwrap();
            let env = Environment::builder()
                .map_size(64 << 20)
                .max_dbs(4)
                .flags(EnvironmentFlags::NO_SYNC)
                .open(dir.path())
                .unwrap();
            let mut rng = Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
            let mut model = Model::new();
            let mut log = Vec::new();
            for t in 0..6 {
                log.push(format!("-- txn {t}"));
                let mut txn = env.begin_rw_txn().unwrap();
                let mut m2 = model.clone();
                step(&mut txn, &mut rng, &mut m2, 0, &mut log);
                if rng.below(4) == 0 {
                    log.push("abort".into());
                    txn.abort();
                } else {
                    log.push("commit".into());
                    txn.commit().unwrap();
                    model = m2;
                }
                let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| audit(&env)));
                assert!(
                    r.is_ok(),
                    "seed {seed}: audit failed after:\n{}",
                    log.join("\n")
                );
            }
        }
    }
}
