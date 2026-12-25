use std::collections::{BTreeSet, VecDeque};

use stateright::{Checker as _, Model, Property};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum TreeKind {
    Empty,
    Old,
    New,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
struct DirSlot {
    kind: TreeKind,
    has_dot: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum SwapMode {
    Exchange,
    ThreeStep,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum Phase {
    Idle,
    StagingCreated(SwapMode),
    ThreeStepAside,
    NeedDotPreserve {
        displaced_is_aside: bool,
        mode: SwapMode,
    },
    StagedCreated,
    StagedReplaced {
        displaced_is_aside: bool,
        mode: SwapMode,
        moved_dot: bool,
    },
    PreserveFailedRestore {
        displaced_is_aside: bool,
        mode: SwapMode,
    },
    ThreeStepPreserveFailedNeedOld,
    RollbackDotsRestored {
        displaced_is_aside: bool,
        mode: SwapMode,
    },
    RollbackThreeStepAside {
        displaced_is_aside: bool,
    },
    RollbackThreeStepRestored {
        displaced_is_aside: bool,
    },
    RollbackSwappedBack {
        displaced_is_aside: bool,
        from_rollback: bool,
    },
    Crashed,
    Recovering,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum SwapOutcome {
    Committed,
    RolledBack,
    AbortedOnFailure,
    Recovered,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct SwapState {
    target: Option<DirSlot>,
    staging: Option<DirSlot>,
    aside: Option<DirSlot>,
    tmp_new: Option<DirSlot>,
    unfinished: bool,
    initially_had_dot: bool,
    saw_swap: bool,
    outcome: Option<SwapOutcome>,
    crashed_in_three_step_aside: bool,
    crashed_in_rollback_aside: bool,
    phase: Phase,
}

impl SwapState {
    fn displaced(&self, displaced_is_aside: bool) -> Option<DirSlot> {
        if displaced_is_aside {
            self.aside
        } else {
            self.staging
        }
    }

    fn displaced_mut(&mut self, displaced_is_aside: bool) -> &mut Option<DirSlot> {
        if displaced_is_aside {
            &mut self.aside
        } else {
            &mut self.staging
        }
    }

    fn dot_exists_anywhere(&self) -> bool {
        [self.target, self.staging, self.aside, self.tmp_new]
            .into_iter()
            .flatten()
            .any(|slot| slot.has_dot)
    }

    fn has_no_leftovers(&self) -> bool {
        self.staging.is_none() && self.aside.is_none() && self.tmp_new.is_none() && !self.unfinished
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum SwapAction {
    StartSwap(SwapMode),
    PlaceIntoEmpty,
    ExchangeAtomic,
    ThreeStepMoveAside,
    ThreeStepPlaceNew,
    ThreeStepPlaceFail,
    PreserveDotsOk,
    PreserveDotsFail,
    RestoreAfterPreserveFail,
    ThreeStepRestoreOldAfterPreserveFail,
    Commit,
    RollbackCreated,
    RollbackRestoreDots,
    RollbackExchangeBack,
    RollbackThreeStepMoveNewAside,
    RollbackThreeStepRestoreOld,
    RollbackThreeStepRestoreFail,
    RollbackThreeStepMoveNewToDisplaced,
    AbortDisplaced,
    Crash,
    BeginRecover,
    RecoverStep,
}

#[derive(Clone, Copy, Default)]
struct SwapModel {
    drop_dot_on_recover_bug: bool,
    disable_rollback: bool,
}

impl SwapModel {
    fn recover_slot(&self, slot: &mut Option<DirSlot>, target: &mut Option<DirSlot>) -> bool {
        let Some(mut dir) = slot.take() else {
            return false;
        };
        if dir.has_dot && !self.drop_dot_on_recover_bug {
            let dst = target.get_or_insert(DirSlot {
                kind: TreeKind::Empty,
                has_dot: false,
            });
            if !dst.has_dot {
                dst.has_dot = true;
                dir.has_dot = false;
            }
        }
        let _ = dir;
        true
    }
}

impl Model for SwapModel {
    type State = SwapState;
    type Action = SwapAction;

    fn init_states(&self) -> Vec<Self::State> {
        vec![
            SwapState {
                target: Some(DirSlot {
                    kind: TreeKind::Old,
                    has_dot: true,
                }),
                staging: None,
                aside: None,
                tmp_new: None,
                unfinished: false,
                initially_had_dot: true,
                saw_swap: false,
                outcome: None,
                crashed_in_three_step_aside: false,
                crashed_in_rollback_aside: false,
                phase: Phase::Idle,
            },
            SwapState {
                target: None,
                staging: None,
                aside: None,
                tmp_new: None,
                unfinished: false,
                initially_had_dot: false,
                saw_swap: false,
                outcome: None,
                crashed_in_three_step_aside: false,
                crashed_in_rollback_aside: false,
                phase: Phase::Idle,
            },
        ]
    }

    fn actions(&self, state: &Self::State, actions: &mut Vec<Self::Action>) {
        match state.phase {
            Phase::Idle => {
                if !state.saw_swap {
                    actions.push(SwapAction::StartSwap(SwapMode::Exchange));
                    actions.push(SwapAction::StartSwap(SwapMode::ThreeStep));
                }
            }
            Phase::StagingCreated(mode) => {
                if state.target.is_none() {
                    actions.push(SwapAction::PlaceIntoEmpty);
                } else {
                    match mode {
                        SwapMode::Exchange => actions.push(SwapAction::ExchangeAtomic),
                        SwapMode::ThreeStep => actions.push(SwapAction::ThreeStepMoveAside),
                    }
                }
                actions.push(SwapAction::Crash);
            }
            Phase::ThreeStepAside => {
                actions.push(SwapAction::ThreeStepPlaceNew);
                actions.push(SwapAction::ThreeStepPlaceFail);
                actions.push(SwapAction::Crash);
            }
            Phase::NeedDotPreserve { .. } => {
                actions.push(SwapAction::PreserveDotsOk);
                actions.push(SwapAction::PreserveDotsFail);
                actions.push(SwapAction::Crash);
            }
            Phase::StagedCreated => {
                actions.push(SwapAction::Commit);
                if !self.disable_rollback {
                    actions.push(SwapAction::RollbackCreated);
                }
                actions.push(SwapAction::Crash);
            }
            Phase::StagedReplaced { .. } => {
                actions.push(SwapAction::Commit);
                if !self.disable_rollback {
                    actions.push(SwapAction::RollbackRestoreDots);
                }
                actions.push(SwapAction::Crash);
            }
            Phase::PreserveFailedRestore { .. } => {
                actions.push(SwapAction::RestoreAfterPreserveFail);
                actions.push(SwapAction::Crash);
            }
            Phase::ThreeStepPreserveFailedNeedOld => {
                actions.push(SwapAction::ThreeStepRestoreOldAfterPreserveFail);
                actions.push(SwapAction::Crash);
            }
            Phase::RollbackDotsRestored { mode, .. } => {
                match mode {
                    SwapMode::Exchange => actions.push(SwapAction::RollbackExchangeBack),
                    SwapMode::ThreeStep => actions.push(SwapAction::RollbackThreeStepMoveNewAside),
                }
                actions.push(SwapAction::Crash);
            }
            Phase::RollbackThreeStepAside { .. } => {
                actions.push(SwapAction::RollbackThreeStepRestoreOld);
                actions.push(SwapAction::RollbackThreeStepRestoreFail);
                actions.push(SwapAction::Crash);
            }
            Phase::RollbackThreeStepRestored { .. } => {
                actions.push(SwapAction::RollbackThreeStepMoveNewToDisplaced);
                actions.push(SwapAction::Crash);
            }
            Phase::RollbackSwappedBack { .. } => {
                actions.push(SwapAction::AbortDisplaced);
                actions.push(SwapAction::Crash);
            }
            Phase::Crashed => {
                actions.push(SwapAction::BeginRecover);
            }
            Phase::Recovering => {
                actions.push(SwapAction::RecoverStep);
                actions.push(SwapAction::Crash);
            }
        }
    }

    fn next_state(&self, state: &Self::State, action: Self::Action) -> Option<Self::State> {
        let mut next = state.clone();
        match action {
            SwapAction::StartSwap(mode) => {
                next.staging = Some(DirSlot {
                    kind: TreeKind::New,
                    has_dot: false,
                });
                next.saw_swap = true;
                next.phase = Phase::StagingCreated(mode);
            }
            SwapAction::PlaceIntoEmpty => {
                next.target = next.staging.take();
                next.phase = Phase::StagedCreated;
            }
            SwapAction::ExchangeAtomic => {
                std::mem::swap(&mut next.staging, &mut next.target);
                next.phase = Phase::NeedDotPreserve {
                    displaced_is_aside: false,
                    mode: SwapMode::Exchange,
                };
            }
            SwapAction::ThreeStepMoveAside => {
                next.aside = next.target.take();
                next.phase = Phase::ThreeStepAside;
            }
            SwapAction::ThreeStepPlaceNew => {
                next.target = next.staging.take();
                next.phase = Phase::NeedDotPreserve {
                    displaced_is_aside: true,
                    mode: SwapMode::ThreeStep,
                };
            }
            SwapAction::ThreeStepPlaceFail => {
                next.target = next.aside.take();
                next.staging = None;
                next.outcome = Some(SwapOutcome::AbortedOnFailure);
                next.phase = Phase::Idle;
            }
            SwapAction::PreserveDotsOk => {
                let Phase::NeedDotPreserve {
                    displaced_is_aside,
                    mode,
                } = state.phase
                else {
                    return None;
                };
                let mut moved_dot = false;
                if let Some(mut displaced) = next.displaced(displaced_is_aside)
                    && displaced.has_dot
                    && let Some(target) = &mut next.target
                    && !target.has_dot
                {
                    target.has_dot = true;
                    displaced.has_dot = false;
                    *next.displaced_mut(displaced_is_aside) = Some(displaced);
                    moved_dot = true;
                }
                next.phase = Phase::StagedReplaced {
                    displaced_is_aside,
                    mode,
                    moved_dot,
                };
            }
            SwapAction::PreserveDotsFail => {
                let Phase::NeedDotPreserve {
                    displaced_is_aside,
                    mode,
                } = state.phase
                else {
                    return None;
                };
                next.phase = Phase::PreserveFailedRestore {
                    displaced_is_aside,
                    mode,
                };
            }
            SwapAction::RestoreAfterPreserveFail => {
                let Phase::PreserveFailedRestore {
                    displaced_is_aside,
                    mode,
                } = state.phase
                else {
                    return None;
                };
                match mode {
                    SwapMode::Exchange => {
                        let old = next.displaced_mut(displaced_is_aside).take();
                        let new = next.target.take();
                        next.target = old;
                        *next.displaced_mut(displaced_is_aside) = new;
                        next.phase = Phase::RollbackSwappedBack {
                            displaced_is_aside,
                            from_rollback: false,
                        };
                    }
                    SwapMode::ThreeStep => {
                        next.staging = next.target.take();
                        next.phase = Phase::ThreeStepPreserveFailedNeedOld;
                    }
                }
            }
            SwapAction::ThreeStepRestoreOldAfterPreserveFail => {
                next.target = next.aside.take();
                next.phase = Phase::RollbackSwappedBack {
                    displaced_is_aside: false,
                    from_rollback: false,
                };
            }
            SwapAction::Commit => {
                match state.phase {
                    Phase::StagedCreated => {}
                    Phase::StagedReplaced {
                        displaced_is_aside, ..
                    } => {
                        *next.displaced_mut(displaced_is_aside) = None;
                    }
                    _ => return None,
                }
                next.outcome = Some(SwapOutcome::Committed);
                next.phase = Phase::Idle;
            }
            SwapAction::RollbackCreated => {
                next.staging = next.target.take();
                next.staging = None;
                next.outcome = Some(SwapOutcome::RolledBack);
                next.phase = Phase::Idle;
            }
            SwapAction::RollbackRestoreDots => {
                let Phase::StagedReplaced {
                    displaced_is_aside,
                    mode,
                    moved_dot,
                } = state.phase
                else {
                    return None;
                };
                if moved_dot
                    && let Some(mut displaced) = next.displaced(displaced_is_aside)
                    && let Some(target) = &mut next.target
                    && target.has_dot
                {
                    target.has_dot = false;
                    displaced.has_dot = true;
                    *next.displaced_mut(displaced_is_aside) = Some(displaced);
                }
                next.phase = Phase::RollbackDotsRestored {
                    displaced_is_aside,
                    mode,
                };
            }
            SwapAction::RollbackExchangeBack => {
                let Phase::RollbackDotsRestored {
                    displaced_is_aside, ..
                } = state.phase
                else {
                    return None;
                };
                let old = next.displaced_mut(displaced_is_aside).take();
                let new = next.target.take();
                next.target = old;
                *next.displaced_mut(displaced_is_aside) = new;
                next.phase = Phase::RollbackSwappedBack {
                    displaced_is_aside,
                    from_rollback: true,
                };
            }
            SwapAction::RollbackThreeStepMoveNewAside => {
                let Phase::RollbackDotsRestored {
                    displaced_is_aside, ..
                } = state.phase
                else {
                    return None;
                };
                next.tmp_new = next.target.take();
                next.phase = Phase::RollbackThreeStepAside { displaced_is_aside };
            }
            SwapAction::RollbackThreeStepRestoreOld => {
                let Phase::RollbackThreeStepAside { displaced_is_aside } = state.phase else {
                    return None;
                };
                next.target = next.displaced_mut(displaced_is_aside).take();
                next.phase = Phase::RollbackThreeStepRestored { displaced_is_aside };
            }
            SwapAction::RollbackThreeStepRestoreFail => {
                next.target = next.tmp_new.take();
                next.unfinished = true;
                next.phase = Phase::Crashed;
            }
            SwapAction::RollbackThreeStepMoveNewToDisplaced => {
                let Phase::RollbackThreeStepRestored { displaced_is_aside } = state.phase else {
                    return None;
                };
                *next.displaced_mut(displaced_is_aside) = next.tmp_new.take();
                next.phase = Phase::RollbackSwappedBack {
                    displaced_is_aside,
                    from_rollback: true,
                };
            }
            SwapAction::AbortDisplaced => {
                let Phase::RollbackSwappedBack {
                    displaced_is_aside,
                    from_rollback,
                } = state.phase
                else {
                    return None;
                };
                if next
                    .displaced(displaced_is_aside)
                    .is_some_and(|dir| !dir.has_dot)
                {
                    *next.displaced_mut(displaced_is_aside) = None;
                }
                next.outcome = Some(if from_rollback {
                    SwapOutcome::RolledBack
                } else {
                    SwapOutcome::AbortedOnFailure
                });
                next.phase = Phase::Idle;
            }
            SwapAction::Crash => {
                if state.phase == Phase::ThreeStepAside {
                    next.crashed_in_three_step_aside = true;
                }
                if matches!(state.phase, Phase::RollbackThreeStepAside { .. }) {
                    next.crashed_in_rollback_aside = true;
                }
                next.unfinished = true;
                next.phase = Phase::Crashed;
            }
            SwapAction::BeginRecover => {
                next.phase = Phase::Recovering;
            }
            SwapAction::RecoverStep => {
                let moved = self.recover_slot(&mut next.tmp_new, &mut next.target)
                    || self.recover_slot(&mut next.aside, &mut next.target)
                    || self.recover_slot(&mut next.staging, &mut next.target);
                if !moved {
                    next.unfinished = false;
                    next.outcome = Some(SwapOutcome::Recovered);
                    next.phase = Phase::Idle;
                }
            }
        }
        Some(next)
    }

    fn properties(&self) -> Vec<Property<Self>> {
        vec![
            Property::<Self>::always("dot_entry_never_lost", |_, s| {
                !s.initially_had_dot
                    || (s.dot_exists_anywhere()
                        && (s.phase != Phase::Idle || s.target.is_some_and(|slot| slot.has_dot)))
            }),
            Property::<Self>::always("no_leftovers_when_idle", |_, s| {
                s.phase != Phase::Idle || s.has_no_leftovers()
            }),
            Property::<Self>::always("no_deadlock_outside_idle", |model, s| {
                if s.phase == Phase::Idle {
                    return true;
                }
                let mut actions = Vec::new();
                model.actions(s, &mut actions);
                !actions.is_empty()
            }),
            Property::<Self>::sometimes("reaches_committed_new", |_, s| {
                s.phase == Phase::Idle
                    && s.outcome == Some(SwapOutcome::Committed)
                    && s.target
                        == Some(DirSlot {
                            kind: TreeKind::New,
                            has_dot: true,
                        })
            }),
            Property::<Self>::sometimes("reaches_rolled_back_old", |_, s| {
                s.phase == Phase::Idle
                    && s.outcome == Some(SwapOutcome::RolledBack)
                    && s.target
                        == Some(DirSlot {
                            kind: TreeKind::Old,
                            has_dot: true,
                        })
            }),
            Property::<Self>::sometimes("recovers_after_three_step_crash", |_, s| {
                s.phase == Phase::Idle
                    && s.outcome == Some(SwapOutcome::Recovered)
                    && s.crashed_in_three_step_aside
                    && s.target.is_some_and(|slot| slot.has_dot)
            }),
            Property::<Self>::sometimes("recovers_after_rollback_crash", |_, s| {
                s.phase == Phase::Idle
                    && s.outcome == Some(SwapOutcome::Recovered)
                    && s.crashed_in_rollback_aside
                    && s.target.is_some_and(|slot| slot.has_dot)
            }),
        ]
    }
}

fn collect_reachable_crashed_states(model: &SwapModel) -> Vec<SwapState> {
    let mut visited = BTreeSet::new();
    let mut queue = VecDeque::new();
    let mut crashed = Vec::new();
    for init in model.init_states() {
        let key = format!("{init:?}");
        if visited.insert(key) {
            queue.push_back(init);
        }
    }
    let mut actions = Vec::new();
    while let Some(state) = queue.pop_front() {
        if state.phase == Phase::Crashed {
            crashed.push(state.clone());
        }
        actions.clear();
        model.actions(&state, &mut actions);
        for &action in &actions {
            if let Some(next) = model.next_state(&state, action) {
                let key = format!("{next:?}");
                if visited.insert(key) {
                    queue.push_back(next);
                }
            }
        }
    }
    crashed
}

#[test]
fn swap_state_machine_preserves_dot_entries_and_recovers_cleanly() {
    let model = SwapModel::default();
    let checker = model.checker().spawn_bfs().join();
    checker.assert_properties();
    assert!(checker.is_done());

    let crashed = collect_reachable_crashed_states(&model);
    assert!(!crashed.is_empty());
    for start in crashed {
        let mut cur = model.next_state(&start, SwapAction::BeginRecover).unwrap();
        for _ in 0..8 {
            if cur.phase == Phase::Idle {
                break;
            }
            cur = model.next_state(&cur, SwapAction::RecoverStep).unwrap();
        }
        assert_eq!(cur.phase, Phase::Idle, "failed to recover from {start:?}");
        assert!(cur.has_no_leftovers(), "leftovers after recovery: {cur:?}");
        if cur.initially_had_dot {
            assert!(
                cur.target.is_some_and(|slot| slot.has_dot),
                "dot entry lost after recovery from {start:?}"
            );
        }
    }
}

#[test]
fn swap_model_detects_dot_entry_loss_during_recovery() {
    let broken = SwapModel {
        drop_dot_on_recover_bug: true,
        ..SwapModel::default()
    };
    let checker = broken.checker().spawn_bfs().join();
    assert!(
        checker.discovery("dot_entry_never_lost").is_some(),
        "expected model checker to find dot-entry loss counterexample"
    );
}

#[test]
fn swap_model_rollback_witness_fails_when_rollback_is_disabled() {
    let no_rollback = SwapModel {
        disable_rollback: true,
        ..SwapModel::default()
    };
    let checker = no_rollback.checker().spawn_bfs().join();
    assert!(
        checker.discovery("reaches_rolled_back_old").is_none(),
        "crash recovery must not satisfy the explicit rollback witness"
    );
}
