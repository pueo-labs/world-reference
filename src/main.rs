#![forbid(unsafe_code)]
use shoreline::{Action, Edit, Shoreline, Visitor};
use std::{env, path::Path, process::ExitCode};

fn run(args: &[String]) -> Result<(), String> {
    match args {
        [place, out] if place == "place" => {
            let mut world = Shoreline::default();
            let receipt = world
                .commit(
                    Visitor::Builder,
                    Edit {
                        id: 1,
                        expected: 0,
                        action: Action::Place,
                    },
                )
                .map_err(|e| format!("{e:?}"))?;
            world.save(Path::new(out)).map_err(|e| e.to_string())?;
            println!("dock/signal {receipt:?}");
        }
        [describe, input, role] if describe == "describe" => {
            let visitor = match role.as_str() {
                "builder" => Visitor::Builder,
                "operator" => Visitor::Operator,
                "observer" => Visitor::Observer,
                _ => return Err("invalid role".into()),
            };
            let world = Shoreline::restore(Path::new(input)).map_err(|e| e.to_string())?;
            let signal = world.signal(visitor).ok_or("no signal placed")?;
            println!("{}", signal.json());
        }
        [inspect, input] if inspect == "inspect" => {
            let world = Shoreline::restore(Path::new(input)).map_err(|e| e.to_string())?;
            println!(
                "dock/signal {:?}, placed {:?}",
                world.current(),
                world.placement()
            );
        }
        [toggle, input, out, id, expected] if toggle == "toggle" => {
            let mut world = Shoreline::restore(Path::new(input)).map_err(|e| e.to_string())?;
            let receipt = world
                .commit(
                    Visitor::Operator,
                    Edit {
                        id: id.parse().map_err(|_| "invalid id")?,
                        expected: expected.parse().map_err(|_| "invalid revision")?,
                        action: Action::Toggle,
                    },
                )
                .map_err(|e| format!("{e:?}"))?;
            world.save(Path::new(out)).map_err(|e| e.to_string())?;
            println!("dock/signal {receipt:?}");
        }
        _ => {
            return Err(
                "usage: shoreline place OUT | inspect IN | describe IN ROLE | toggle IN OUT ID EXPECTED".into(),
            );
        }
    }
    Ok(())
}
fn main() -> ExitCode {
    match run(&env::args().skip(1).collect::<Vec<_>>()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}
