use stateright::{Checker as _, Model, Property};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum DamagedState {
    PresentDamaged,
    MovedAside,
    RebuiltClean,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum BuildState {
    Absent,
    PresentTainted,
    Unreachable,
    MovedAside,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum RepairOutcome {
    Success,
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum RepairPhase {
    Idle,
    ScanningBuilds,
    Scanned { saw_a: bool, saw_b: bool },
    LockedCheckMeanwhile { saw_a: bool, saw_b: bool },
    LockedMovingBuilds { saw_a: bool, saw_b: bool },
    LockedWritingRecord,
    LockedMovingDamaged,
    LockedPlacingReplacement,
    DeletingAsides { outcome: RepairOutcome },
    Done(RepairOutcome),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum InstallPhase {
    Idle,
    HoldingReadLock,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct RepairState {
    damaged_entry: DamagedState,
    build_a: BuildState,
    build_b: BuildState,
    aside_count: u8,
    exclusive_lock: bool,
    install_read_lock: bool,
    repair_phase: RepairPhase,
    install_phase: InstallPhase,
    repair_fault: bool,
    partial_build_move_failed: bool,
    retried_cleanup: bool,
    repair_succeeded: bool,
    served_tainted_after_repair: bool,
    rescan_triggered: bool,
    crashed_once: bool,
    install_ops: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum RepairAction {
    RepairStartScan,
    RepairFinishScan,
    RepairAcquireExclusive,
    RepairCheckMeanwhile,
    RepairMoveBuildsOk,
    RepairMoveBuildsFail,
    InvalidateStuckBuilds,
    RepairWriteRecordOk,
    RepairWriteRecordFail,
    RepairMoveDamagedOk,
    RepairMoveDamagedFail,
    RepairPlaceReplacementOk,
    RepairPlaceReplacementFail,
    RepairDeleteAsideStep,
    PowerLoss,
    InstallAcquireRead,
    InstallServeBuild,
    InstallSaveBuildB,
    InstallReleaseRead,
}

#[derive(Clone, Copy, Default)]
struct RepairProtocolModel {
    skip_meanwhile_check: bool,
    hold_lock_during_delete: bool,
    ignore_move_failure: bool,
}

impl RepairProtocolModel {
    fn in_active_repair(phase: RepairPhase) -> bool {
        !matches!(phase, RepairPhase::Idle | RepairPhase::Done(_))
    }

    fn has_any_present_tainted_build(state: &RepairState) -> bool {
        state.build_a == BuildState::PresentTainted || state.build_b == BuildState::PresentTainted
    }
}

impl Model for RepairProtocolModel {
    type State = RepairState;
    type Action = RepairAction;

    fn init_states(&self) -> Vec<Self::State> {
        vec![RepairState {
            damaged_entry: DamagedState::PresentDamaged,
            build_a: BuildState::PresentTainted,
            build_b: BuildState::Absent,
            aside_count: 0,
            exclusive_lock: false,
            install_read_lock: false,
            repair_phase: RepairPhase::Idle,
            install_phase: InstallPhase::Idle,
            repair_fault: false,
            partial_build_move_failed: false,
            retried_cleanup: false,
            repair_succeeded: false,
            served_tainted_after_repair: false,
            rescan_triggered: false,
            crashed_once: false,
            install_ops: 0,
        }]
    }

    fn actions(&self, state: &Self::State, actions: &mut Vec<Self::Action>) {
        match state.repair_phase {
            RepairPhase::Idle => {
                if state.damaged_entry == DamagedState::PresentDamaged {
                    actions.push(RepairAction::RepairStartScan);
                }
            }
            RepairPhase::ScanningBuilds => {
                actions.push(RepairAction::RepairFinishScan);
            }
            RepairPhase::Scanned { .. } => {
                if !state.install_read_lock && !state.exclusive_lock {
                    actions.push(RepairAction::RepairAcquireExclusive);
                }
            }
            RepairPhase::LockedCheckMeanwhile { .. } => {
                actions.push(RepairAction::RepairCheckMeanwhile);
            }
            RepairPhase::LockedMovingBuilds { .. } => {
                actions.push(RepairAction::RepairMoveBuildsOk);
                actions.push(RepairAction::RepairMoveBuildsFail);
                actions.push(RepairAction::InvalidateStuckBuilds);
            }
            RepairPhase::LockedWritingRecord => {
                actions.push(RepairAction::RepairWriteRecordOk);
                actions.push(RepairAction::RepairWriteRecordFail);
            }
            RepairPhase::LockedMovingDamaged => {
                actions.push(RepairAction::RepairMoveDamagedOk);
                actions.push(RepairAction::RepairMoveDamagedFail);
            }
            RepairPhase::LockedPlacingReplacement => {
                actions.push(RepairAction::RepairPlaceReplacementOk);
                actions.push(RepairAction::RepairPlaceReplacementFail);
            }
            RepairPhase::DeletingAsides { .. } => {
                actions.push(RepairAction::RepairDeleteAsideStep);
            }
            RepairPhase::Done(RepairOutcome::Failed)
                if state.partial_build_move_failed && !state.retried_cleanup =>
            {
                actions.push(RepairAction::RepairStartScan);
            }
            RepairPhase::Done(_) => {}
        }

        if !state.crashed_once && Self::in_active_repair(state.repair_phase) {
            actions.push(RepairAction::PowerLoss);
        }

        match state.install_phase {
            InstallPhase::Idle => {
                if !state.exclusive_lock && state.install_ops < 2 {
                    actions.push(RepairAction::InstallAcquireRead);
                }
            }
            InstallPhase::HoldingReadLock => {
                if Self::has_any_present_tainted_build(state) {
                    actions.push(RepairAction::InstallServeBuild);
                }
                if state.build_b == BuildState::Absent
                    && state.damaged_entry == DamagedState::PresentDamaged
                {
                    actions.push(RepairAction::InstallSaveBuildB);
                }
                actions.push(RepairAction::InstallReleaseRead);
            }
        }
    }

    fn next_state(&self, state: &Self::State, action: Self::Action) -> Option<Self::State> {
        let mut next = state.clone();
        match action {
            RepairAction::RepairStartScan => {
                next.retried_cleanup |= state.partial_build_move_failed;
                next.repair_fault = false;
                next.partial_build_move_failed = false;
                next.repair_phase = RepairPhase::ScanningBuilds;
            }
            RepairAction::RepairFinishScan => {
                next.repair_phase = RepairPhase::Scanned {
                    saw_a: next.build_a == BuildState::PresentTainted,
                    saw_b: next.build_b == BuildState::PresentTainted,
                };
            }
            RepairAction::RepairAcquireExclusive => {
                let RepairPhase::Scanned { saw_a, saw_b } = state.repair_phase else {
                    return None;
                };
                next.exclusive_lock = true;
                next.repair_phase = RepairPhase::LockedCheckMeanwhile { saw_a, saw_b };
            }
            RepairAction::RepairCheckMeanwhile => {
                let RepairPhase::LockedCheckMeanwhile { saw_a, saw_b } = state.repair_phase else {
                    return None;
                };
                let saved_meanwhile = (!saw_a && next.build_a == BuildState::PresentTainted)
                    || (!saw_b && next.build_b == BuildState::PresentTainted);
                if saved_meanwhile && !self.skip_meanwhile_check {
                    next.exclusive_lock = false;
                    next.rescan_triggered = true;
                    next.repair_phase = RepairPhase::ScanningBuilds;
                } else {
                    next.repair_phase = RepairPhase::LockedMovingBuilds { saw_a, saw_b };
                }
            }
            RepairAction::RepairMoveBuildsOk => {
                let RepairPhase::LockedMovingBuilds { saw_a, saw_b } = state.repair_phase else {
                    return None;
                };
                if saw_a && next.build_a == BuildState::PresentTainted {
                    next.build_a = BuildState::MovedAside;
                    next.aside_count = next.aside_count.saturating_add(1);
                }
                if saw_b && next.build_b == BuildState::PresentTainted {
                    next.build_b = BuildState::MovedAside;
                    next.aside_count = next.aside_count.saturating_add(1);
                }
                next.repair_phase = RepairPhase::LockedWritingRecord;
            }
            RepairAction::InvalidateStuckBuilds => {
                for build in [&mut next.build_a, &mut next.build_b] {
                    if *build == BuildState::PresentTainted {
                        *build = BuildState::Unreachable;
                    }
                }
                next.repair_phase = RepairPhase::LockedWritingRecord;
            }
            RepairAction::RepairMoveBuildsFail => {
                let RepairPhase::LockedMovingBuilds { saw_a, saw_b } = state.repair_phase else {
                    return None;
                };
                let retired_a = saw_a && next.build_a == BuildState::PresentTainted;
                if retired_a {
                    next.build_a = BuildState::MovedAside;
                    next.aside_count = next.aside_count.saturating_add(1);
                }
                if retired_a && saw_b && next.build_b == BuildState::PresentTainted {
                    next.partial_build_move_failed = true;
                }
                next.repair_fault = true;
                if self.ignore_move_failure {
                    next.repair_phase = RepairPhase::LockedWritingRecord;
                } else {
                    if !self.hold_lock_during_delete {
                        next.exclusive_lock = false;
                    }
                    next.repair_phase = RepairPhase::DeletingAsides {
                        outcome: RepairOutcome::Failed,
                    };
                }
            }
            RepairAction::RepairWriteRecordOk => {
                next.repair_phase = RepairPhase::LockedMovingDamaged;
            }
            RepairAction::RepairWriteRecordFail => {
                next.repair_fault = true;
                if !self.hold_lock_during_delete {
                    next.exclusive_lock = false;
                }
                next.repair_phase = RepairPhase::DeletingAsides {
                    outcome: RepairOutcome::Failed,
                };
            }
            RepairAction::RepairMoveDamagedOk => {
                next.damaged_entry = DamagedState::MovedAside;
                next.aside_count = next.aside_count.saturating_add(1);
                next.repair_phase = RepairPhase::LockedPlacingReplacement;
            }
            RepairAction::RepairMoveDamagedFail => {
                next.repair_fault = true;
                if !self.hold_lock_during_delete {
                    next.exclusive_lock = false;
                }
                next.repair_phase = RepairPhase::DeletingAsides {
                    outcome: RepairOutcome::Failed,
                };
            }
            RepairAction::RepairPlaceReplacementOk => {
                next.damaged_entry = DamagedState::RebuiltClean;
                if !self.hold_lock_during_delete {
                    next.exclusive_lock = false;
                }
                next.repair_phase = RepairPhase::DeletingAsides {
                    outcome: RepairOutcome::Success,
                };
            }
            RepairAction::RepairPlaceReplacementFail => {
                if !self.hold_lock_during_delete {
                    next.exclusive_lock = false;
                }
                next.repair_phase = RepairPhase::DeletingAsides {
                    outcome: RepairOutcome::Success,
                };
            }
            RepairAction::RepairDeleteAsideStep => {
                let RepairPhase::DeletingAsides { outcome } = state.repair_phase else {
                    return None;
                };
                if next.aside_count > 0 {
                    next.aside_count -= 1;
                    if next.build_a == BuildState::MovedAside {
                        next.build_a = BuildState::Absent;
                    } else if next.build_b == BuildState::MovedAside {
                        next.build_b = BuildState::Absent;
                    }
                } else {
                    next.exclusive_lock = false;
                    if outcome == RepairOutcome::Success {
                        next.repair_succeeded = true;
                    }
                    next.repair_phase = RepairPhase::Done(outcome);
                }
            }
            RepairAction::PowerLoss => {
                next.exclusive_lock = false;
                next.install_read_lock = false;
                next.install_phase = InstallPhase::Idle;
                next.crashed_once = true;
                next.repair_fault = false;
                next.partial_build_move_failed = false;
                next.repair_phase = if next.damaged_entry == DamagedState::PresentDamaged {
                    RepairPhase::Idle
                } else {
                    RepairPhase::Done(RepairOutcome::Failed)
                };
            }
            RepairAction::InstallAcquireRead => {
                next.install_read_lock = true;
                next.install_phase = InstallPhase::HoldingReadLock;
                next.install_ops = next.install_ops.saturating_add(1);
            }
            RepairAction::InstallServeBuild => {
                if next.repair_succeeded && Self::has_any_present_tainted_build(&next) {
                    next.served_tainted_after_repair = true;
                }
            }
            RepairAction::InstallSaveBuildB => {
                next.build_b = BuildState::PresentTainted;
            }
            RepairAction::InstallReleaseRead => {
                next.install_read_lock = false;
                next.install_phase = InstallPhase::Idle;
            }
        }
        Some(next)
    }

    fn properties(&self) -> Vec<Property<Self>> {
        vec![
            Property::<Self>::always("exclusive_lock_never_held_during_slow_work", |_, s| {
                let slow_with_lock = s.exclusive_lock
                    && matches!(
                        s.repair_phase,
                        RepairPhase::ScanningBuilds | RepairPhase::DeletingAsides { .. }
                    );
                let lock_conflict = s.exclusive_lock && s.install_read_lock;
                !slow_with_lock && !lock_conflict
            }),
            Property::<Self>::always("no_tainted_build_after_repair", |_, s| {
                !s.served_tainted_after_repair
                    && (!s.repair_succeeded
                        || (!Self::has_any_present_tainted_build(s)
                            && s.damaged_entry != DamagedState::PresentDamaged))
            }),
            Property::<Self>::always("fault_never_reports_success", |_, s| {
                !(s.repair_fault && s.repair_phase == RepairPhase::Done(RepairOutcome::Success))
            }),
            Property::<Self>::sometimes("a_stuck_build_can_remain_after_invalidation", |_, s| {
                s.repair_succeeded && s.build_a == BuildState::Unreachable
            }),
            Property::<Self>::sometimes("repair_succeeds", |_, s| s.repair_succeeded),
            Property::<Self>::sometimes("concurrent_build_triggers_rescan", |_, s| {
                s.rescan_triggered && s.repair_succeeded
            }),
            Property::<Self>::sometimes("partial_build_move_failure_aborts_repair", |_, s| {
                s.partial_build_move_failed
                    && s.build_b == BuildState::PresentTainted
                    && s.repair_phase == RepairPhase::Done(RepairOutcome::Failed)
            }),
            Property::<Self>::sometimes("failed_cleanup_can_be_retried", |_, s| {
                s.retried_cleanup && s.repair_succeeded && !Self::has_any_present_tainted_build(s)
            }),
            Property::<Self>::sometimes("power_loss_recovers_on_next_repair", |_, s| {
                s.crashed_once && s.repair_succeeded
            }),
        ]
    }
}

#[test]
fn store_repair_protocol_satisfies_lock_taint_and_fault_invariants() {
    let checker = RepairProtocolModel::default().checker().spawn_bfs().join();
    checker.assert_properties();
    assert!(checker.is_done());
}

#[test]
fn store_repair_model_catches_missed_concurrent_build_save() {
    let broken = RepairProtocolModel {
        skip_meanwhile_check: true,
        ..RepairProtocolModel::default()
    };
    let checker = broken.checker().spawn_bfs().join();
    assert!(
        checker.discovery("no_tainted_build_after_repair").is_some(),
        "expected model checker to catch tainted build saved between scan and lock"
    );
}

#[test]
fn store_repair_model_catches_lock_held_during_slow_deletion() {
    let broken = RepairProtocolModel {
        hold_lock_during_delete: true,
        ..RepairProtocolModel::default()
    };
    let checker = broken.checker().spawn_bfs().join();
    assert!(
        checker
            .discovery("exclusive_lock_never_held_during_slow_work")
            .is_some(),
        "expected model checker to catch exclusive lock held during deletion"
    );
}

#[test]
fn store_repair_model_catches_silent_move_failure_returning_success() {
    let broken = RepairProtocolModel {
        ignore_move_failure: true,
        ..RepairProtocolModel::default()
    };
    let checker = broken.checker().spawn_bfs().join();
    assert!(
        checker.discovery("fault_never_reports_success").is_some(),
        "expected model checker to catch move failure reporting repair success"
    );
}
