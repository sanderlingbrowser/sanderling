/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Implements traversal over the DOM tree. The traversal starts in sequential
//! mode, and optionally parallelizes as it discovers work.

#![deny(missing_docs)]

use crate::context::{PerThreadTraversalStatistics, StyleContext};
use crate::context::{ThreadLocalStyleContext, TraversalStatistics};
use crate::dom::{SendNode, TElement, TNode};
use crate::parallel;
use crate::scoped_tls::ScopedTLS;
use crate::traversal::{DomTraversal, PreTraverseToken};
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
    let root = token
        .traversal_root()
        .expect("Should've ensured we needed to traverse");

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
    let mut discovered = VecDeque::with_capacity(work_unit_max.max(8) * 2);
    let opaque_root = send_root.opaque();
    let root_depth = send_root.depth();
    discovered.push_back(send_root);
    let mut deferred_tasks = Vec::new();

    let handoff = {
        let mut tlc = ThreadLocalStyleContext::<E>::new();
        tlc.current_dom_depth = root_depth;
        let mut context = StyleContext {
            shared: traversal.shared_context(),
            thread_local: &mut tlc,
        };

        let mut nodes_remaining_at_current_depth = discovered.len();
        let mut handoff_depth = None;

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
                if can_parallelize && discovered.len() >= local_queue_size + work_unit_max {
                    handoff_depth = Some(context.thread_local.current_dom_depth);
                    break;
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
        // Declare the worker-thread contexts only when we actually parallelize.
        let mut scoped_tls = ScopedTLS::<ThreadLocalStyleContext<E>>::new(pool);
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

        // Collect statistics from thread-locals if requested.
        if dump_stats || report_stats {
            for slot in scoped_tls.slots() {
                if let Some(cx) = slot.get_mut() {
                    seq_stats += cx.statistics.clone();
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
