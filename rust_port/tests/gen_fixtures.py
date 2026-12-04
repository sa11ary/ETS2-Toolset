r"""Generate parity fixtures from the proven Python implementation.

Run from the repository root:
    python rust_port\tests\gen_fixtures.py

The Rust test suite compares its own output with this JSON.  This is the main
guard against breaking game/file behaviour during the Rust rewrite.
"""
import json
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "src"))

import game_features  # noqa: E402
import preferences  # noqa: E402
import save_tools  # noqa: E402
import theme  # noqa: E402

SAMPLE_SII = """SiiNunit
{
economy : economy.sii {
 money_account: 125000
 experience_points: 12500
 skills: 0, 0, 0, 0, 0, 0, 0
}
garage : garage.0 {
 garage_id: 0
 status: 0
 data_path: "def/garage/0"
}
vehicle : truck.0 {
 odometer: 123456
 fuel: 0.1
 wear_engine: 0.9
 wear_chassis: 0.8
}
vehicle : trailer.0 {
 odometer: 999
 wear_body: 0.7
}
driver_ai : driver.0 {
 experience_points: 9999
 skills: 0, 0, 0, 0, 0, 0, 0
}
profit_log : profit_log.0 {
 stats_data: 12
 acc_distance_free: 9
}
config : config.sii {
 uset g_console "0"
 uset g_save_format "0"
 uset fps_limit "60"
}
profile : profile.sii {
 language: "english"
 mods: "a.z", "b.z", "a.z"
}
visited_cities: 10
visited_cities_count: 10
}
"""

CONFIG_TEXT = """uset g_console "0"
uset g_save_format "0"
uset fps_limit "60"
uset g_traffic "1"
uset g_page_size "10"
"""

MONEY_INPUTS = [
    "", "   ", "abc", "0", "1", "1500", "1 500", "1 500", "1'500",
    "1к", "1k", "1кк", "1kk", "1м", "1m", "1,500", "1,500,000",
    "-1", "999999999999999999999999",
    "  1 000  ", "2кк", "12м", "1 000 000", "1e6",
]

XP_INPUTS = [-5, 0, 199, 200, 699, 700, 103700, 111000, 999999, 10**9]
LEVEL_INPUTS = [-3, 0, 1, 30, 31, 100, 151, 999]


def money_cases():
    result = []
    for value in MONEY_INPUTS:
        parsed = save_tools.parse_money_input(value)
        # The UI always guards the raw set_money() helper with
        # parse_money_input(), because set_money("") would write 0.  Rust
        # set_money() is fail-closed, so compare against the guarded Python
        # behaviour that real users actually hit.
        if parsed is None:
            edited, changed = SAMPLE_SII, 0
        else:
            edited, changed = save_tools.set_money(SAMPLE_SII, str(parsed))
        result.append({
            "input": value,
            "parsed": parsed,
            "set_changed": changed,
            "set_output": edited if changed else SAMPLE_SII,
        })
    return result


def theme_cases():
    return {
        name: theme.normalize_palette(name)
        for name in theme.theme_names()
    }


def pref_cases():
    defaults = preferences.normalize_preferences({})
    return {key: value for key, value in defaults.items()}


def feature_cases():
    metadata = [
        {
            "key": f.key,
            "title": f.name,
            "category": f.group,
            "scope": f.kind,
        }
        for f in game_features.FEATURES
    ]
    outputs = {}
    for feature in game_features.FEATURES:
        text = CONFIG_TEXT if feature.kind == "config" else SAMPLE_SII
        try:
            result = feature.fn(text)
            if isinstance(result, tuple) and len(result) == 2:
                edited, changed = result
                report = None
            elif isinstance(result, str):
                # Report features are read-only and return just the report text.
                edited, changed, report = text, 0, result
            else:
                raise TypeError(f"unexpected feature result: {type(result).__name__}")
            case = {
                "input": text,
                "output": edited,
                "changed": changed,
            }
            if report is not None:
                case["report"] = report
            outputs[feature.key] = case
        except Exception as exc:
            outputs[feature.key] = {
                "input": text,
                "output": None,
                "changed": 0,
                "error": str(exc),
            }
    return metadata, outputs


def main():
    metadata, outputs = feature_cases()
    fixture = {
        "money": money_cases(),
        "xp": {str(value): save_tools.xp_for_level(value) for value in XP_INPUTS},
        "level": {str(value): save_tools.level_from_xp(value) for value in LEVEL_INPUTS},
        "themes": theme_cases(),
        "prefs": pref_cases(),
        "features": metadata,
        "feature_outputs": outputs,
        "sample_sii": SAMPLE_SII,
    }
    target = Path(__file__).with_name("data") / "python_fixtures.json"
    target.parent.mkdir(parents=True, exist_ok=True)
    target.write_text(
        json.dumps(fixture, ensure_ascii=False, indent=2, sort_keys=True),
        encoding="utf-8",
    )
    print(f"FIXTURES_OK {target} features={len(metadata)} themes={len(fixture['themes'])} prefs={len(fixture['prefs'])}")


if __name__ == "__main__":
    main()
