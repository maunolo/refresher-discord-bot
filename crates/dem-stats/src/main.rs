//! Turns a Deadlock replay (`.dem`, hundreds of MB) into the few KB the bot needs for a match's
//! scoreboard, for when the Deadlock API won't give a custom match's data. The file has the shape
//! of the API's match metadata (`refresher_core::deadlock::Metadata`), so the bot reads it like a
//! match from the API; an admin uploads it on the match's page.
//!
//! `cargo run --release -p refresher-dem-stats -- 145228309.dem` writes `145228309.json` next to
//! it. The match ID comes from the file name (a number), or `--match-id 145228309`; `--out` picks
//! another file.

use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Value};

/// SteamID64 of account 0: the API counts accounts from here (SteamID3).
const STEAM_ID64_BASE: u64 = 76_561_197_960_265_728;
/// Deadlock's teams in a demo: 2 is the Hidden King's (Amber), 3 the Archmother's (Sapphire).
const DEMO_TEAMS: [i64; 2] = [2, 3];
const USAGE: &str = "uso: dem-stats <partida.dem> [--match-id ID] [--out arquivo.json]";

struct Args {
    demo: PathBuf,
    out: PathBuf,
    match_id: u64,
}

fn args() -> Result<Args> {
    let mut demo = None;
    let mut out = None;
    let mut match_id = None;
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--out" => out = Some(PathBuf::from(it.next().context("--out precisa de um arquivo")?)),
            "--match-id" => {
                let id = it.next().context("--match-id precisa de um número")?;
                match_id = Some(id.trim_start_matches('#').parse().context("--match-id precisa de um número")?);
            }
            "-h" | "--help" => {
                println!("{USAGE}");
                std::process::exit(0);
            }
            _ if demo.is_none() => demo = Some(PathBuf::from(arg)),
            _ => bail!("argumento a mais: {arg}"),
        }
    }
    let demo = demo.context(USAGE)?;
    let match_id = match match_id {
        Some(id) => id,
        None => demo
            .file_stem()
            .and_then(|s| s.to_str())
            .and_then(|s| s.parse().ok())
            .context("o nome do arquivo não é o ID da partida: passe --match-id")?,
    };
    let out = out.unwrap_or_else(|| demo.with_extension("json"));
    Ok(Args { demo, out, match_id })
}

/// `0` for the Hidden King, `1` for the Archmother, from a demo team number.
fn team_index(demo_team: i64) -> Option<usize> {
    DEMO_TEAMS.iter().position(|t| *t == demo_team)
}

fn as_i64(value: Option<&boon::FieldValue>) -> Option<i64> {
    match value? {
        boon::FieldValue::Bool(v) => Some(*v as i64),
        boon::FieldValue::I32(v) => Some(*v as i64),
        boon::FieldValue::I64(v) => Some(*v),
        boon::FieldValue::U32(v) => Some(*v as i64),
        boon::FieldValue::U64(v) => i64::try_from(*v).ok(),
        _ => None,
    }
}

fn as_u64(value: Option<&boon::FieldValue>) -> Option<u64> {
    match value? {
        boon::FieldValue::U64(v) => Some(*v),
        other => as_i64(Some(other)).and_then(|v| u64::try_from(v).ok()),
    }
}

fn as_f32(value: Option<&boon::FieldValue>) -> Option<f32> {
    match value? {
        boon::FieldValue::F32(v) => Some(*v),
        _ => None,
    }
}

/// The match's data, as the API's metadata, from the demo's last tick.
fn convert(path: &Path, match_id: u64) -> Result<Value> {
    let parser = boon::Parser::from_file(path).context("não deu para abrir a demo")?;
    parser.verify().context("o arquivo não é uma demo do Deadlock")?;
    let info = parser.file_info().context("a demo não tem o resumo do fim")?;
    let last = info.playback_ticks.context("a demo não diz quantos ticks tem")? - 1;
    let ctx = parser.parse_to_tick(last).context("não deu para ler a demo até o fim")?;

    let mut winner = None;
    let mut duration_s = None;
    let mut players = Vec::new();
    for (_, entity) in ctx.entities().iter() {
        let Some(ser) = ctx.serializers().get(&entity.class_name) else { continue };
        match entity.class_name.as_ref() {
            "CCitadelGameRulesProxy" => {
                let rule = |name: &str| entity.get_by_name(&format!("m_pGameRules.{name}"), ser);
                winner = as_i64(rule("m_iWinningTeam")).and_then(team_index);
                // Once a team wins, the game state turns to the post-game, which starts at the end.
                let started = as_f32(rule("m_flGameStartTime"));
                let ended = as_f32(rule("m_flGameStateStartTime"));
                duration_s = started.zip(ended).map(|(s, e)| (e - s).round() as i64);
            }
            "CCitadelPlayerController" => {
                let field = |name: &str| {
                    entity
                        .get_by_name(&format!("m_PlayerDataGlobal.{name}"), ser)
                        .or_else(|| entity.get_by_name(name, ser))
                };
                let steam_id = as_u64(field("m_steamID")).unwrap_or(0);
                // Spectators and the like: no Steam account, or not on a side.
                let Some(team) = as_i64(field("m_iTeamNum")).and_then(team_index) else { continue };
                if steam_id <= STEAM_ID64_BASE {
                    continue;
                }
                let stat = |name: &str| as_i64(field(name)).unwrap_or(0);
                // Held at the end, in the order they were bought: the bot keeps that order.
                let items: Vec<Value> = (0..)
                    .map_while(|i| as_u64(field(&format!("m_vecUpgrades.{i:04}"))))
                    .enumerate()
                    .map(|(i, id)| json!({ "item_id": id, "game_time_s": i, "sold_time_s": 0 }))
                    .collect();
                players.push(json!({
                    "account_id": steam_id - STEAM_ID64_BASE,
                    "team": team,
                    "hero_id": stat("m_nHeroID"),
                    "kills": stat("m_iPlayerKills"),
                    "deaths": stat("m_iDeaths"),
                    "assists": stat("m_iPlayerAssists"),
                    "net_worth": stat("m_iGoldNetWorth"),
                    "items": items,
                    "stats": [{
                        "player_damage": stat("m_iHeroDamage"),
                        "boss_damage": stat("m_iObjectiveDamage"),
                        "player_healing": stat("m_iHeroHealing"),
                    }],
                }));
            }
            _ => {}
        }
    }
    let winner = winner.ok_or_else(|| anyhow!("a demo acaba antes de um time vencer"))?;
    let duration_s = duration_s
        .filter(|d| *d > 0)
        .ok_or_else(|| anyhow!("a demo não tem o tempo da partida"))?;
    if players.is_empty() {
        bail!("a demo não tem jogadores");
    }
    players.sort_by_key(|p| (p["team"].as_u64(), p["account_id"].as_u64()));
    let build = parser.file_header().ok().and_then(|h| h.build_num);
    Ok(json!({
        "source": "demo",
        "build": build,
        "match_info": {
            "match_id": match_id,
            // The demo doesn't say when it was played: the bot takes the match's own time.
            "start_time": 0,
            "duration_s": duration_s,
            "winning_team": winner,
            "players": players,
        },
    }))
}

fn main() -> Result<()> {
    let args = args()?;
    let data = convert(&args.demo, args.match_id)?;
    let info = &data["match_info"];
    let side = |team: &Value| if team.as_u64() == Some(0) { "Hidden King" } else { "Archmother" };
    let duration = info["duration_s"].as_i64().unwrap_or(0);
    eprintln!(
        "Partida {}: {} venceu em {}:{:02}, {} jogadores.",
        args.match_id,
        side(&info["winning_team"]),
        duration / 60,
        duration % 60,
        info["players"].as_array().map_or(0, Vec::len),
    );
    std::fs::write(&args.out, serde_json::to_string_pretty(&data)?)
        .with_context(|| format!("não deu para escrever {}", args.out.display()))?;
    eprintln!("Salvo em {}: envie na página da partida, em Placar do Deadlock.", args.out.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn demo_teams_become_the_bots_sides() {
        assert_eq!(team_index(2), Some(0), "Amber is the Hidden King's");
        assert_eq!(team_index(3), Some(1), "Sapphire is the Archmother's");
        assert_eq!(team_index(1), None, "spectators");
    }

    /// Against a real demo: `DEM=dems/145228309.dem cargo test -p refresher-dem-stats -- --ignored`.
    #[test]
    #[ignore = "needs a .dem file"]
    fn real_demo() {
        let path = std::env::var("DEM").expect("DEM=path/to/match.dem");
        let data = convert(Path::new(&path), 1).unwrap();
        let players = data["match_info"]["players"].as_array().unwrap();
        assert_eq!(players.len(), 12);
        assert!(players.iter().all(|p| p["hero_id"].as_u64().unwrap() > 0));
        assert!(players.iter().all(|p| !p["items"].as_array().unwrap().is_empty()));
    }
}
