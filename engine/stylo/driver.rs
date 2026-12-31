/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Implements traversal over the DOM tree. The traversal starts in sequential
//! mode, and optionally parallelizes as it discovers work.

#![deny(missing_docs)]

use crate::context::{PerThreadTraversalStatistics, SequentialStyleScratch, StyleContext};
use crate::context::{ThreadLocalStyleContext, TraversalStatistics};
use crate::dom::{SendNode, TElement, TNode};
use crate::parallel;
use crate::scoped_tls::ScopedTLS;
use crate::traversal::{DomTraversal, PreTraverseToken};
use smallvec::SmallVec;
use std::collections::VecDeque;
use std::time::Instant;

#[cfg(feature = "servo")]
fn should_report_statistics() -> bool {
    false
}

#[cfg(feature = "gecko")]
fn should_report_statistics() -> bool {
    unsafe { !crate::gecko_bindings::structs::ServoTraversalStatistics_sSingleton.is_null() }
}

#[cfg(feature = "servo")]
fn report_statistics(_stats: &PerThreadTraversalStatistics) {
    unreachable!("Servo never report stats");
}

#[cfg(feature = "gecko")]
fn report_statistics(stats: &PerThreadTraversalStatistics) {
    // This should only be called in the main thread, or it may be racy
    // to update the statistics in a global variable.
    unsafe {
        debug_assert!(crate::gecko_bindings::bindings::Gecko_IsMainThread());
        let gecko_stats = crate::gecko_bindings::structs::ServoTraversalStatistics_sSingleton;
        (*gecko_stats).mElementsTraversed += stats.elements_traversed;
        (*gecko_stats).mElementsStyled += stats.elements_styled;
        (*gecko_stats).mElementsMatched += stats.elements_matched;
        (*gecko_stats).mStylesShared += stats.styles_shared;
        (*gecko_stats).mStylesReused += stats.styles_reused;
    }
}

fn with_pool_in_place_scope<'scope>(
    work_unit_max: usize,
    pool: Option<&rayon::ThreadPool>,
    closure: impl FnOnce(Option<&rayon::ScopeFifo<'scope>>) + Send + 'scope,
) {
    if work_unit_max == 0 || pool.is_none() {
        closure(None);
    } else {
        let pool = pool.unwrap();
        pool.in_place_scope_fifo(|scope| {
            #[cfg(feature = "gecko")]
            debug_assert_eq!(
                pool.current_thread_index(),
                Some(0),
                "Main thread should be the first thread"
            );
            if cfg!(feature = "gecko") || pool.current_thread_index().is_some() {
                closure(Some(scope));
            } else {
                scope.spawn_fifo(|scope| closure(Some(scope)));
            }
        });
    }
}

/// See documentation of the pref for performance characteristics.
fn work_unit_max() -> usize {
    crate::pref!("layout.css.stylo-work-unit-size") as usize
}

/// Do a DOM traversal for top-down and (optionally) bottom-up processing, generic over `D`.
///
/// We use an adaptive traversal strategy. We start out with simple sequential processing, until we
/// arrive at a wide enough level in the DOM that the parallel traversal would parallelize it.
/// If a thread pool is provided, we then transfer control over to the parallel traversal.
///
/// Returns true if the traversal was parallel, and also returns the statistics object containing
/// information on nodes traversed (on nightly only). Not all of its fields will be initialized
/// since we don't call finish().
pub fn traverse_dom<E, D>(
    traversal: &D,
    token: PreTraverseToken<E>,
    pool: Option<&rayon::ThreadPool>,
) -> E
where
    E: TElement,
    D: DomTraversal<E>,
{
    let mut scratch = SequentialStyleScratch::new();
    traverse_dom_with_scratch(traversal, token, pool, &mut scratch)
}

/// Sanderling: Like [`traverse_dom`], but reuses `scratch`'s persistent cross-reflow
/// `RuleCache`, Tier 1 `PersistentMpc`, and `TreeCountingCaches` across reflows, avoids
/// allocating a `VecDeque` for single-element traversals, publishes `scratch.mpc` for
/// lock-free read-only lookups if execution hands off to the Rayon thread pool, and merges
/// zero-contention per-worker `mpc_pending` batches back into `scratch.mpc` once joined.
pub fn traverse_dom_with_scratch<E, D>(
    traversal: &D,
    token: PreTraverseToken<E>,
    pool: Option<&rayon::ThreadPool>,
    scratch: &mut SequentialStyleScratch,
) -> E
where
    E: TElement,
    D: DomTraversal<E>,
{
    let root = token
        .traversal_root()
        .expect("Should've ensured we needed to traverse");

    scratch.sync_epoch(traversal.shared_context().stylist.style_cache_epoch());

    let report_stats = should_report_statistics();
    let dump_stats = traversal.shared_context().options.dump_style_statistics;
    let start_time = if dump_stats {
        Some(Instant::now())
    } else {
        None
    };

    // Process the nodes breadth-first. This helps keep similar traversal characteristics for the
    // style sharing cache.
    let work_unit_max = work_unit_max();

    let send_root = unsafe { SendNode::new(root.as_node()) };
    let mut seq_stats = PerThreadTraversalStatistics::default();
    let mut ran_parallel = false;

    // Sanderling: start sequentially on the calling thread without allocating `ScopedTLS` or
    // bouncing into the Rayon thread pool. Most incremental restyles touch only a handful of
    // nodes and never reach the parallel work threshold; bouncing to a worker thread on Windows
    // costs tens to hundreds of microseconds per reflow. Only enter Rayon once a BFS level
    // actually exceeds the parallel threshold.
    let local_queue_size =
        crate::pref!("layout.css.stylo-local-work-queue.in-main-thread") as usize;
    let can_parallelize = work_unit_max > 0 && pool.is_some();
    let parallel_handoff_threshold = local_queue_size + work_unit_max;
    let mut discovered = VecDeque::new();
    let opaque_root = send_root.opaque();
    let root_depth = send_root.depth();
    let mut deferred_tasks = Vec::new();

    struct ScratchGuard<'a, E: TElement> {
        tlc: ThreadLocalStyleContext<E>,
        scratch: &'a mut SequentialStyleScratch,
    }
    impl<E: TElement> Drop for ScratchGuard<'_, E> {
        fn drop(&mut self) {
            self.tlc.restore_into_scratch(self.scratch);
        }
    }

    let handoff = {
        let tlc = ThreadLocalStyleContext::<E>::with_scratch(scratch);
        let mut guard = ScratchGuard { tlc, scratch };
        guard.tlc.current_dom_depth = root_depth;
        let mut context = StyleContext {
            shared: traversal.shared_context(),
            thread_local: &mut guard.tlc,
        };

        let mut handoff_depth = None;

        // Sanderling: Unroll depth 0 (`send_root`) into a stack-allocated `SmallVec` so
        // single-element traversals never heap-allocate a `VecDeque`.
        let mut root_children = SmallVec::<[SendNode<E::ConcreteNode>; 8]>::new();
        let mut root_children_to_process = 0isize;
        traversal.process_preorder(&mut context, *send_root, |n| {
            root_children_to_process += 1;
            root_children.push(unsafe { SendNode::new(n) });
        });
        traversal.handle_postorder_traversal(
            &mut context,
            opaque_root,
            *send_root,
            root_children_to_process,
        );

        if !root_children.is_empty() {
            context.thread_local.current_dom_depth += 1;
            let num_root_children = root_children.len();
            discovered.reserve(num_root_children.max(16));
            discovered.extend(root_children);

            if can_parallelize && discovered.len() >= parallel_handoff_threshold {
                handoff_depth = Some(context.thread_local.current_dom_depth);
            } else {
                let mut nodes_remaining_at_current_depth = discovered.len();
                while let Some(node) = discovered.pop_front() {
                    let mut children_to_process = 0isize;
                    traversal.process_preorder(&mut context, *node, |n| {
                        children_to_process += 1;
                        discovered.push_back(unsafe { SendNode::new(n) });
                    });

                    traversal.handle_postorder_traversal(
                        &mut context,
                        opaque_root,
                        *node,
                        children_to_process,
                    );

                    nodes_remaining_at_current_depth -= 1;

                    if nodes_remaining_at_current_depth == 0 {
                        context.thread_local.current_dom_depth += 1;
                        nodes_remaining_at_current_depth = discovered.len();
                        if can_parallelize && discovered.len() >= parallel_handoff_threshold {
                            handoff_depth = Some(context.thread_local.current_dom_depth);
                            break;
                        }
                    }
                }
            }
        }

        if handoff_depth.is_some() && !context.thread_local.tasks.is_empty() {
            deferred_tasks = std::mem::take(&mut *context.thread_local.tasks);
        }
        if dump_stats || report_stats {
            seq_stats = context.thread_local.statistics.clone();
        }
        handoff_depth
    };

    if let Some(handoff_depth) = handoff {
        ran_parallel = true;
        // Sanderling: Capture the cache epoch before publishing `scratch.mpc` so we can
        // verify no mid-traversal epoch bump occurred before merging worker `mpc_pending`
        // batches back into `scratch.mpc`.
        let parallel_epoch = traversal.shared_context().stylist.style_cache_epoch();
        scratch.mpc.sync_epoch(parallel_epoch);
        // Declare the worker-thread contexts only when we actually parallelize.
        let mut scoped_tls = ScopedTLS::<ThreadLocalStyleContext<E>>::new(pool);
        // SAFETY: `with_pool_in_place_scope` uses `pool.in_place_scope_fifo`, which joins all
        // spawned Rayon tasks before returning, so `&scratch.mpc` outlives all parallel readers.
        unsafe {
            traversal
                .shared_context()
                .parallel_mpc
                .with_borrowed(&scratch.mpc, || {
                    with_pool_in_place_scope(work_unit_max, pool, |maybe_scope| {
                        let mut tlc = scoped_tls.ensure(parallel::create_thread_local_context);
                        tlc.current_dom_depth = handoff_depth;
                        if !deferred_tasks.is_empty() {
                            tlc.tasks.extend(deferred_tasks);
                        }

                        let mut context = StyleContext {
                            shared: traversal.shared_context(),
                            thread_local: &mut tlc,
                        };

                        if let Some(scope) = maybe_scope && discovered.len() > local_queue_size {
                            parallel::distribute_work(
                                discovered.drain(local_queue_size..),
                                opaque_root,
                                work_unit_max,
                                handoff_depth,
                                scope,
                                traversal,
                                &scoped_tls,
                            );
                        }

                        parallel::style_trees(
                            &mut context,
                            discovered,
                            opaque_root,
                            work_unit_max,
                            maybe_scope,
                            traversal,
                            &scoped_tls,
                        );
                    });
                });
        }

        // Sanderling: Merge zero-contention per-worker `mpc_pending` batches into
        // `scratch.mpc` now that all Rayon workers have joined. If `style_cache_epoch`
        // advanced mid-traversal, `sync_epoch` clears stale entries and skips pre-bump data.
        let final_epoch = traversal.shared_context().stylist.style_cache_epoch();
        scratch.mpc.sync_epoch(final_epoch);
        let merge_mpc = final_epoch == parallel_epoch;
        if merge_mpc || dump_stats || report_stats {
            for slot in scoped_tls.slots() {
                if let Some(cx) = slot.get_mut() {
                    if merge_mpc && !cx.mpc_pending.is_empty() {
                        scratch
                            .mpc
                            .insert_batch(final_epoch, cx.mpc_pending.drain(..));
                    }
                    if dump_stats || report_stats {
                        seq_stats += cx.statistics.clone();
                    }
                }
            }
        }
    }

    if dump_stats || report_stats {
        if report_stats {
            report_statistics(&seq_stats);
        }
        // dump statistics to stdout if requested
        if dump_stats {
            let stats =
                TraversalStatistics::new(seq_stats, traversal, ran_parallel, start_time.unwrap());
            if stats.is_large {
                println!("{}", stats);
            }
        }
    }

    root
}
