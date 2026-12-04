//! Environment-gated probe against a real installed game.
//!
//! Nothing here runs in CI unless `ETS2MS_PROBE_REAL=1` is set.  It exists to
//! inspect the definitions actually shipped by the game while porting the
//! purchase planner, and deliberately skips when no installation is present.
//!
//! Optional variables:
//! * `ETS2MS_PROBE_GAME` — `ats` (default) or `ets2`;
//! * `ETS2MS_PROBE_EXE` — path to the game executable;
//! * `ETS2MS_PROBE_MODEL` — catalog model to inspect in detail;
//! * `ETS2MS_PROBE_SAVE` — decoded-from-binary save used for a single-model plan.

use ets2_toolset::sii_binary;
use ets2_toolset::truck_catalog::{self, TruckCatalog};
use ets2_toolset::truck_purchase;
use regex::Regex;
use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

const ATS_EXE: &str = r"C:\Program Files (x86)\Steam\steamapps\common\American Truck Simulator\bin\win_x64\amtrucks.exe";
const ETS2_EXE: &str = r"C:\Program Files (x86)\Steam\steamapps\common\Euro Truck Simulator 2\bin\win_x64\eurotrucks2.exe";
const ATS_SAVE: &str = r"C:\Users\Administrator\Documents\American Truck Simulator\profiles\4B6F6C6164696B\save\autosave\game.sii";

fn probe_enabled() -> bool {
    env::var("ETS2MS_PROBE_REAL")
        .map(|value| value == "1")
        .unwrap_or(false)
}

fn summary(definition: &truck_catalog::Definition) -> String {
    let mut fields = Vec::new();
    for key in [
        "slot_name",
        "offset",
        "price",
        "unlock",
        "torque",
        "power",
        "hp",
        "suitable_for",
        "conflict_with",
        "defaults",
        "fallback",
        "overrides",
    ] {
        let direct = definition.values.get(key).cloned();
        let indexed: Vec<String> = {
            let prefix = format!("{}[", key);
            let mut pairs: Vec<(usize, String)> = definition
                .values
                .iter()
                .filter_map(|(name, value)| {
                    let index = name
                        .strip_prefix(&prefix)?
                        .strip_suffix(']')?
                        .parse()
                        .ok()?;
                    Some((index, value.clone()))
                })
                .collect();
            pairs.sort();
            pairs.into_iter().map(|(_, value)| value).collect()
        };
        let mut values = Vec::new();
        if let Some(value) = direct {
            values.push(value);
        }
        values.extend(indexed);
        if !values.is_empty() {
            fields.push(format!("{}=[{}]", key, values.join(",")));
        }
    }
    format!(
        "{} {} {} {}",
        definition.unit_type,
        definition.unit_id,
        definition.path,
        fields.join(" ")
    )
}

#[test]
fn probe_real_catalog_and_save() {
    if !probe_enabled() {
        eprintln!("skipping real-game probe (set ETS2MS_PROBE_REAL=1 to enable)");
        return;
    }
    let game = env::var("ETS2MS_PROBE_GAME").unwrap_or_else(|_| "ats".to_string());
    let exe = PathBuf::from(
        env::var("ETS2MS_PROBE_EXE")
            .unwrap_or_else(|_| if game == "ets2" { ETS2_EXE } else { ATS_EXE }.to_string()),
    );
    let started = Instant::now();
    let catalog = TruckCatalog::from_install(&game, &exe).expect("real catalog");
    println!(
        "CATALOG_LOAD_SECONDS {:.2}",
        started.elapsed().as_secs_f64()
    );
    assert!(
        catalog.models.len() > 0 && catalog.defs.len() > 0,
        "real catalog must expose models and definitions"
    );
    println!(
        "CATALOG game={} root={} models={} defs={} previews={} paths={}",
        catalog.game,
        catalog.root.display(),
        catalog.models.len(),
        catalog.defs.len(),
        catalog.previews.len(),
        catalog.paths.len()
    );
    let mut models: Vec<String> = catalog.models.keys().cloned().collect();
    models.sort();
    println!("MODELS {}", models.join(" "));
    let model = env::var("ETS2MS_PROBE_MODEL").unwrap_or_else(|_| {
        models
            .first()
            .cloned()
            .unwrap_or_else(|| "unknown".to_string())
    });
    let defs = catalog.defs_for_model(&model);
    println!(
        "MODEL {} data={:?} defs={}",
        model,
        catalog.models.get(&model),
        defs.len()
    );
    // A small sample is enough to prove definitions came from the install;
    // dumping thousands of lines made this probe needlessly slow.
    for definition in defs.iter().take(12) {
        println!("DEF {}", summary(definition));
    }
    if defs.len() > 12 {
        println!("DEF ... {} more", defs.len() - 12);
    }

    let save =
        PathBuf::from(env::var("ETS2MS_PROBE_SAVE").unwrap_or_else(|_| ATS_SAVE.to_string()));
    if save.is_file() {
        let raw = fs::read(&save).expect("read save");
        let (text, kind) = sii_binary::decode_sii(&raw).expect("decode save");
        println!("SAVE {} kind={} bytes={}", save.display(), kind, text.len());
        let options = truck_purchase::inventory(&text, &catalog);
        let owned: Vec<&str> = options
            .iter()
            .filter(|option| option.owned)
            .map(|option| option.model.as_str())
            .collect();
        let buyable: Vec<&str> = options
            .iter()
            .filter(|option| option.can_buy())
            .map(|option| option.model.as_str())
            .collect();
        println!(
            "INVENTORY options={} owned={} buyable={}",
            options.len(),
            owned.len(),
            buyable.len()
        );
        println!("OWNED {}", owned.join(" "));
        let buy_all = env::var("ETS2MS_PROBE_ALL")
            .map(|v| v == "1")
            .unwrap_or(false);
        let wanted: BTreeSet<String> = [model.clone()].into_iter().collect();
        let wanted = if buy_all { None } else { Some(&wanted) };
        match truck_purchase::prepare_purchase(&text, &game, &catalog, wanted) {
            Ok(plan) => {
                if let Ok(output) = env::var("ETS2MS_PROBE_WRITE") {
                    fs::write(&output, &plan.text).expect("write plan");
                    println!("WROTE_PLAN {}", output);
                }
                println!("PLAN {}", plan.report.summary().replace('\n', " | "));
                for added in &plan.report.added {
                    println!(
                        "ADDED model={} vehicle={} garage={} slot={} accessories={} upgrades={}",
                        added.model,
                        added.vehicle_id,
                        added.garage,
                        added.slot,
                        added.accessories,
                        added.upgrades
                    );
                }
                // Show definitions fitted to each new vehicle in the plan.
                let lines = ets2_toolset::sii::lines(&plan.text);
                let units = ets2_toolset::sii::parse_units(&plan.text);
                let mut by_id = BTreeMap::new();
                for unit in &units {
                    by_id.insert(unit.id.as_str(), unit);
                }
                for added in &plan.report.added {
                    if let Some(unit) = by_id.get(added.vehicle_id.as_str()) {
                        let block = ets2_toolset::sii::unit_block(&lines, unit);
                        for reference in ets2_toolset::sii::array_values(&block, "accessories") {
                            let reference = reference.trim();
                            if let Some(accessory) = by_id.get(reference) {
                                let acc_block = ets2_toolset::sii::unit_block(&lines, accessory);
                                let data_path = Regex::new(r#"(?m)^\s*data_path:\s*"([^"]+)""#)
                                    .expect("data_path regex");
                                if let Some(caps) = data_path.captures(&acc_block) {
                                    println!("FITTED {} {}", added.model, &caps[1]);
                                }
                            }
                        }
                    }
                }
            }
            Err(error) => println!("PLAN ERROR {error}"),
        }
    }
    let _ = Path::new(&exe);
}
