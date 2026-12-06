#![allow(clippy::disallowed_types)]
use tamma_desktop_lib::lifecycle::{transition, LifecycleEvent as E, LifecycleState as S};

// Declaring the iterable cases and the exhaustive match together makes a new
// variant a compile error until its expected transitions are supplied.
macro_rules! matrix {
    (events: [$($event:ident),+]; states: $($state:ident => [$($next:expr),+]);+ $(;)?) => {{
        let events = [$(E::$event),+];
        for state in [$(S::$state),+] {
            let expected = match state { $(S::$state => [$($next),+]),+ };
            for (event, expect) in events.into_iter().zip(expected) {
                match event { $(E::$event => ()),+ }
                assert_eq!(transition(state, event), expect, "{state:?} + {event:?}");
            }
        }
    }};
}

#[test]
fn lifecycle_accepts_exactly_the_supported_transitions() {
    use S::*;
    matrix! {
        events: [BeginConnect, DaemonAttached, DaemonUnavailable, DaemonLost, WindowCloseRequested, WindowReopened];
        states:
        Starting => [Some(Connecting), None, None, None, None, None];
        Connecting => [None, Some(Ready), Some(Detached), Some(Detached), None, None];
        Ready => [None, None, None, Some(Detached), Some(Background), None];
        Background => [None, None, None, Some(Detached), None, Some(Ready)];
        Closing => [None, None, None, None, None, None];
        Detached => [Some(Connecting), None, None, None, Some(Background), None];
        DaemonDraining => [None, None, None, None, None, None];
        DaemonStopping => [None, None, None, None, None, None];
        Failed => [Some(Connecting), None, None, None, None, None];
    }
}
