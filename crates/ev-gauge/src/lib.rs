//! Measurement for native applications: perf cases, samples, a counting
//! allocator, instruction counters, and comparison with a baseline.

mod args;
mod baseline;
mod compare;
mod load;
mod report;
mod runner;
mod stats;

pub mod alloc;
pub mod cpu;

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Instant;

pub use baseline::Baseline;
pub use runner::{Case, Run, measure};
pub use stats::{Sample, Stats};

use compare::{Env, Finding};

/// Runs the harness as a command: parses `args` (everything after
/// `perf`), runs cases, prints the report, compares with the baseline,
/// optionally writes it. Returns the process exit code: 0 ok, 1
/// regression or over budget, 2 usage.
pub fn main(cases: &[Case], baseline_path: &Path, args: &[String]) -> u8 {
    let opts = match args::parse(args) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("{e}\n{}", args::USAGE);
            return 2;
        }
    };
    let selected: Vec<&Case> = cases
        .iter()
        .filter(|c| opts.prefixes.is_empty() || opts.prefixes.iter().any(|p| c.name.starts_with(p)))
        .collect();
    if opts.list {
        for case in &selected {
            println!("{}", case.name);
        }
        return 0;
    }
    if selected.is_empty() {
        eprintln!("no case matches {:?}\n{}", opts.prefixes, args::USAGE);
        return 2;
    }
    let baseline = match Baseline::load(baseline_path) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };

    let high_load = load::high_load();
    let gate = load::wait_for_calm(high_load);
    if gate.high {
        eprintln!(
            "warning: load {:.2} is above {high_load}: timing failures are warnings",
            gate.load.unwrap_or(0.0)
        );
        if opts.write_baseline && !opts.force {
            eprintln!("refusing to write a baseline under high load; use --force");
            return 1;
        }
    }
    let env = Env {
        counting: alloc::installed(),
        instructions: cpu::thread_instructions().is_some(),
        loaded: gate.high,
    };
    if !env.counting {
        println!(
            "note: counting allocator not installed: allocations are not measured or compared"
        );
    }
    if !env.instructions {
        println!(
            "note: instruction counters unavailable: instructions are not measured or compared"
        );
    }

    let started = Instant::now();
    let run = run_all(&selected, &baseline, &opts, env);
    print!("{}", report::table(&run.rows));
    println!("{}", report::LEGEND);
    println!(
        "{}",
        report::summary(
            selected.len(),
            run.failures,
            started.elapsed(),
            &load::machine(),
            gate.load
        )
    );

    let mut code = u8::from(run.failures > 0);
    if let Some(path) = &opts.json {
        let this_run = Baseline {
            note: opts.note.clone().unwrap_or_default(),
            cases: run.stats.clone(),
        };
        if let Err(e) = this_run.save(path) {
            eprintln!("{e}");
            code = 1;
        }
    }
    if opts.write_baseline {
        let mut merged = baseline;
        merged.merge(run.stats, opts.note);
        match merged.save(baseline_path) {
            Ok(()) => println!("wrote {}", baseline_path.display()),
            Err(e) => {
                eprintln!("{e}");
                code = 1;
            }
        }
    }
    code
}

/// What a pass over the selected cases produced.
struct Pass {
    rows: Vec<Vec<String>>,
    stats: BTreeMap<String, Stats>,
    failures: usize,
}

fn run_all(selected: &[&Case], baseline: &Baseline, opts: &args::Options, env: Env) -> Pass {
    let mut pass = Pass {
        rows: Vec::new(),
        stats: BTreeMap::new(),
        failures: 0,
    };
    for case in selected {
        match runner::run_case(case, opts.rounds) {
            Ok(runner::Measured {
                stats,
                allocating,
                timed,
            }) => {
                let declared = compare::Declared {
                    zero_alloc: case.zero_alloc,
                    report_only: case.report_only,
                    allocating,
                    timed,
                };
                let base = baseline.cases.get(case.name);
                let budget_ns = u64::try_from(case.budget.as_nanos()).unwrap_or(u64::MAX);
                let outcome = compare::compare(&stats, base, budget_ns, declared, env);
                // a baseline write accepts the new numbers; only the budget
                // and a declared zero_alloc still gate.
                let gating = if opts.write_baseline {
                    outcome.failures.contains(&Finding::OverBudget)
                        || outcome.failures.contains(&Finding::ZeroAlloc)
                } else {
                    outcome.failed()
                };
                pass.failures += usize::from(gating);
                pass.rows
                    .push(report::row(case.name, &stats, base, &outcome, env));
                pass.stats.insert(case.name.to_string(), stats);
            }
            Err(e) => {
                pass.failures += 1;
                pass.rows.push(report::error_row(case.name, &e));
            }
        }
    }
    pass
}
