use shoreline::{Action::*, Edit, Refusal::*, Shoreline, Visitor::*};
use std::{fs, process::Command};

const PLACE: Edit = Edit {
    id: 1,
    expected: 0,
    action: Place,
};
const SWITCH: Edit = Edit {
    id: 1,
    expected: 1,
    action: Toggle,
};

#[test]
fn permissions_conflicts_and_retries() {
    let mut world = Shoreline::default();
    assert_eq!(world.commit(Operator, PLACE), Err(Forbidden));
    assert_eq!(
        world.commit(
            Builder,
            Edit {
                expected: 0,
                ..SWITCH
            }
        ),
        Err(Conflict)
    );
    let preview = world.preview(Builder, PLACE).unwrap();
    assert!(world.current().is_none());
    assert_eq!(world.commit(Builder, PLACE), Ok(preview));
    assert_eq!(world.commit(Observer, SWITCH), Err(Forbidden));
    assert_eq!(world.commit(Builder, SWITCH), Err(ReusedId));
    assert_eq!(
        world.commit(
            Builder,
            Edit {
                id: 2,
                expected: 1,
                ..PLACE
            }
        ),
        Err(Conflict)
    );
    let first = world.commit(Operator, SWITCH).unwrap();
    assert!(first.lit);
    assert_eq!(
        world.commit(Builder, Edit { id: 2, ..SWITCH }),
        Err(Conflict)
    );
    let second = world
        .commit(
            Builder,
            Edit {
                id: 2,
                expected: 2,
                ..SWITCH
            },
        )
        .unwrap();
    assert!(!second.lit);
    assert_eq!(world.commit(Operator, SWITCH), Ok(first));
    assert_eq!(world.current(), Some(second));
}

#[test]
fn two_visitors_with_real_process_restarts() {
    let root = std::env::temp_dir().join(format!("shore-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let run = |args: &[&str], success: bool| {
        let result = Command::new(env!("CARGO_BIN_EXE_shoreline"))
            .current_dir(&root)
            .args(args)
            .output()
            .unwrap();
        assert_eq!(result.status.success(), success, "{result:?}");
        String::from_utf8(result.stdout).unwrap()
    };
    run(&[], false);
    run(&["place", "one"], true);
    run(&["place", "one"], false);
    run(&["describe", "one", "unknown"], false);
    let first = run(&["describe", "one", "builder"], true);
    assert_eq!(
        first.trim(),
        r#"{"schema":1,"id":"dock/signal","revision":1,"lit":false,"placed_by":"builder","last_author":"builder","last_operation":"1","actions":["toggle"],"bounds_cm":{"min":[80,0,270],"max":[120,150,330]}}"#
    );
    let native = Shoreline::restore(&root.join("one"))
        .unwrap()
        .signal(Operator)
        .unwrap();
    assert_eq!(native.json(), first.trim());
    run(&["toggle", "one", "two", "1", "0"], false);
    assert!(!root.join("two").exists());
    let receipt = run(&["toggle", "one", "two", "1", "1"], true);
    assert_eq!(run(&["toggle", "two", "retry", "1", "1"], true), receipt);
    let observer = run(&["describe", "retry", "observer"], true);
    assert_eq!(
        observer.trim(),
        r#"{"schema":1,"id":"dock/signal","revision":2,"lit":true,"placed_by":"builder","last_author":"operator","last_operation":"1","actions":[],"bounds_cm":{"min":[80,0,270],"max":[120,150,330]}}"#
    );
    let operator = run(&["describe", "retry", "operator"], true);
    assert_eq!(operator, observer.replace("[]", r#"["toggle"]"#));
    let state = run(&["inspect", "retry"], true);
    for expected in ["Builder", "Operator", "revision: 2", "lit: true"] {
        assert!(state.contains(expected));
    }
    let valid = fs::read(root.join("two")).unwrap();
    let invalid = |bytes: &[u8]| {
        fs::write(root.join("bad"), bytes).unwrap();
        assert!(Shoreline::restore(&root.join("bad")).is_err());
    };
    for len in 0..valid.len() {
        invalid(&valid[..len]);
    }
    for index in [0, 8, 16, 17] {
        let mut bad = valid.clone();
        bad[index] = 255;
        invalid(&bad);
    }
    let mut bad = valid.clone();
    bad[16] = 2;
    invalid(&bad);
    bad = valid;
    bad.push(0);
    invalid(&bad);
    for file in ["one", "two", "retry", "bad"] {
        fs::remove_file(root.join(file)).unwrap();
    }
    fs::remove_dir(root).unwrap();
}

#[test]
fn full_history_still_serves_retries_after_restart() {
    let mut world = Shoreline::default();
    world.commit(Builder, PLACE).unwrap();
    let toggle = |expected| Edit {
        id: expected,
        expected,
        action: Toggle,
    };
    for expected in 1..1024 {
        world.commit(Operator, toggle(expected)).unwrap();
    }
    let path = std::env::temp_dir().join(format!("shore-limit-{}", std::process::id()));
    world.save(&path).unwrap();
    let mut restored = Shoreline::restore(&path).unwrap();
    fs::remove_file(path).unwrap();
    assert!(!restored.signal(Operator).unwrap().can_toggle);
    assert!(!restored.signal(Builder).unwrap().can_toggle);
    assert_eq!(restored.commit(Operator, toggle(1024)), Err(Full));
    assert_eq!(restored.commit(Operator, SWITCH).unwrap().revision, 2);
    assert_eq!(restored.current(), world.current());
}

#[test]
fn native_collision_and_action_parity() {
    use shoreline::SignalView;
    let mut world = Shoreline::default();
    assert!(world.signal(Builder).is_none());
    let placement = world.commit(Builder, PLACE).unwrap();
    let view = world.signal(Operator).unwrap();
    assert_eq!(view.placement, placement);
    assert_eq!(view.current, placement);
    for visitor in [Operator, Builder, Observer] {
        let fresh = Edit {
            id: u64::MAX,
            ..SWITCH
        };
        assert_eq!(
            world.signal(visitor).unwrap().can_toggle,
            world.preview(visitor, fresh).is_ok()
        );
    }
    let bounds = SignalView::COLLISION;
    let native = SignalView::unreal_collision();
    assert_eq!(native.min, [270, -120, 0]);
    assert_eq!(native.max, [330, -80, 150]);
    for x in [79, 80, 100, 120, 121] {
        for y in [-1, 0, 75, 150, 151] {
            for z in [269, 270, 300, 330, 331] {
                let inside =
                    (80..=120).contains(&x) && (0..=150).contains(&y) && (270..=330).contains(&z);
                assert_eq!(bounds.contains([x, y, z]), inside);
                assert_eq!(native.contains([z, -x, y]), inside);
            }
        }
    }
}
