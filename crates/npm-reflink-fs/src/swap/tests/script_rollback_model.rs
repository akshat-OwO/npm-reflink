use stateright::{Checker as _, Model, Property};

const ALL_PACKAGES: u8 = 0b11;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Phase {
    Published,
    Withdrawing,
    AsideFull,
    Restoring,
    RolledBack,
    Stopped,
    Crashed,
    Recovering,
    Recovered,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct RollbackState {
    has_lockfile: bool,
    in_tree: u8,
    aside: Option<u8>,
    has_old_links: bool,
    phase: Phase,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum RollbackAction {
    RemoveLockfile,
    CreateAside,
    MovePackage(u8),
    MoveFails,
    AllMoved,
    DeleteAside,
    RestoreLinks,
    Crash,
    BeginRecover,
    SweepAside,
}

#[derive(Clone, Copy, Default)]
struct ScriptRollbackModel {
    removes_the_lockfile_last: bool,
    aside_escapes_recovery: bool,
}

impl ScriptRollbackModel {
    fn can_move(&self, state: &RollbackState) -> bool {
        !state.has_lockfile || self.removes_the_lockfile_last
    }
}

impl Model for ScriptRollbackModel {
    type State = RollbackState;
    type Action = RollbackAction;

    fn init_states(&self) -> Vec<Self::State> {
        vec![RollbackState {
            has_lockfile: true,
            in_tree: ALL_PACKAGES,
            aside: None,
            has_old_links: false,
            phase: Phase::Published,
        }]
    }

    fn actions(&self, state: &Self::State, actions: &mut Vec<Self::Action>) {
        match state.phase {
            Phase::Published => {
                if state.has_lockfile && !self.removes_the_lockfile_last {
                    actions.push(RollbackAction::RemoveLockfile);
                }
                if self.can_move(state) {
                    actions.push(RollbackAction::CreateAside);
                }
                actions.push(RollbackAction::Crash);
            }
            Phase::Withdrawing => {
                for package in [0b01, 0b10] {
                    if state.in_tree & package != 0 {
                        actions.push(RollbackAction::MovePackage(package));
                    }
                }
                if state.in_tree == 0 {
                    actions.push(RollbackAction::AllMoved);
                } else {
                    actions.push(RollbackAction::MoveFails);
                }
                actions.push(RollbackAction::Crash);
            }
            Phase::AsideFull => {
                actions.push(RollbackAction::DeleteAside);
                actions.push(RollbackAction::Crash);
            }
            Phase::Restoring => {
                actions.push(RollbackAction::RestoreLinks);
                actions.push(RollbackAction::Crash);
            }
            Phase::RolledBack if state.has_lockfile => {
                actions.push(RollbackAction::RemoveLockfile);
            }
            Phase::Crashed => actions.push(RollbackAction::BeginRecover),
            Phase::Recovering => {
                actions.push(RollbackAction::SweepAside);
                actions.push(RollbackAction::Crash);
            }
            Phase::RolledBack | Phase::Stopped | Phase::Recovered => {}
        }
    }

    fn next_state(&self, state: &Self::State, action: Self::Action) -> Option<Self::State> {
        let mut next = state.clone();
        match action {
            RollbackAction::RemoveLockfile => next.has_lockfile = false,
            RollbackAction::CreateAside => {
                next.aside = Some(0);
                next.phase = Phase::Withdrawing;
            }
            RollbackAction::MovePackage(package) => {
                next.in_tree &= !package;
                next.aside = Some(state.aside? | package);
            }
            RollbackAction::AllMoved => next.phase = Phase::AsideFull,
            RollbackAction::MoveFails => {
                next.aside = None;
                next.phase = Phase::Stopped;
            }
            RollbackAction::DeleteAside => {
                next.aside = None;
                next.phase = Phase::Restoring;
            }
            RollbackAction::RestoreLinks => {
                next.has_old_links = true;
                next.phase = Phase::RolledBack;
            }
            RollbackAction::Crash => next.phase = Phase::Crashed,
            RollbackAction::BeginRecover => next.phase = Phase::Recovering,
            RollbackAction::SweepAside => {
                if !self.aside_escapes_recovery {
                    next.aside = None;
                }
                next.phase = Phase::Recovered;
            }
        }
        Some(next)
    }

    fn properties(&self) -> Vec<Property<Self>> {
        vec![
            Property::<Self>::always("npm_never_trusts_a_partial_tree", |_, s| {
                !s.has_lockfile || s.in_tree == ALL_PACKAGES
            }),
            Property::<Self>::always("nothing_is_left_beside_the_tree", |_, s| {
                let has_ended = matches!(
                    s.phase,
                    Phase::RolledBack | Phase::Stopped | Phase::Recovered
                );
                !has_ended || s.aside.is_none()
            }),
            Property::<Self>::always("a_finished_rollback_leaves_no_package", |_, s| {
                s.phase != Phase::RolledBack || s.in_tree == 0
            }),
            Property::<Self>::always("a_finished_rollback_puts_the_old_links_back", |_, s| {
                s.phase != Phase::RolledBack || s.has_old_links
            }),
            Property::<Self>::sometimes("finishes", |_, s| {
                s.phase == Phase::RolledBack && !s.has_lockfile
            }),
            Property::<Self>::sometimes("recovers_with_half_the_packages", |_, s| {
                s.phase == Phase::Recovered && s.in_tree == 0b01
            }),
        ]
    }
}

#[test]
fn a_script_rollback_killed_at_any_step_leaves_a_tree_npm_rebuilds() {
    let checker = ScriptRollbackModel::default().checker().spawn_bfs().join();
    checker.assert_properties();
    assert!(checker.is_done());
}

#[test]
fn the_model_finds_a_partial_tree_that_npm_trusts() {
    let broken = ScriptRollbackModel {
        removes_the_lockfile_last: true,
        ..ScriptRollbackModel::default()
    };
    let checker = broken.checker().spawn_bfs().join();
    assert!(
        checker
            .discovery("npm_never_trusts_a_partial_tree")
            .is_some()
    );
}

#[test]
fn the_model_finds_packages_that_recovery_misses() {
    let broken = ScriptRollbackModel {
        aside_escapes_recovery: true,
        ..ScriptRollbackModel::default()
    };
    let checker = broken.checker().spawn_bfs().join();
    assert!(
        checker
            .discovery("nothing_is_left_beside_the_tree")
            .is_some()
    );
}
