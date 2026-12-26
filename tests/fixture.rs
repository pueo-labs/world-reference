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
    run(&["toggle", "one", "two", "1", "0"], false);
    assert!(!root.join("two").exists());
    let receipt = run(&["toggle", "one", "two", "1", "1"], true);
    assert_eq!(run(&["toggle", "two", "retry", "1", "1"], true), receipt);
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
    assert_eq!(restored.commit(Operator, toggle(1024)), Err(Full));
    assert_eq!(restored.commit(Operator, SWITCH).unwrap().revision, 2);
    assert_eq!(restored.current(), world.current());
}
