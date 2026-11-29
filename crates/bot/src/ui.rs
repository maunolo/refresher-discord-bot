//! What players see in Discord: the camp's queue message, its check-in message and one message
//! per match. Admin actions live on the web admin page, so the only buttons here are the players'
//! own.

use std::collections::HashMap;

use serenity::all::{ButtonStyle, CreateActionRow, CreateButton, CreateEmbed, CreateEmbedFooter, Mentionable, UserId};

use crate::db::{CampState, MatchPlayerRow, MatchPoints, OpenMatch, PlayerRow, PlayerStats};
use crate::queue::Role;
use crate::ranking::{self, Standing};

pub const CAPTAIN_LINK_LABEL: &str = "Link do capitão";

pub fn mention(user_id: i64) -> String {
    UserId::new(user_id as u64).mention().to_string()
}

/// One team's mentions, one per line: captains first, then by role.
fn team_list(state: &CampState, players: &[MatchPlayerRow], side: &str) -> String {
    let mut team: Vec<&MatchPlayerRow> = players.iter().filter(|p| p.side == side).collect();
    if team.is_empty() {
        return "_vazio_".to_string();
    }
    let role_of = |user_id: i64| {
        state
            .players
            .iter()
            .find(|p| p.user_id == user_id)
            .and_then(|p| p.role)
    };
    let role_order =
        |user_id: i64| role_of(user_id).and_then(|role| Role::ALL.iter().position(|r| *r == role));
    // Players without a role last.
    team.sort_by_key(|p| (!p.is_captain, role_order(p.user_id).unwrap_or(usize::MAX), p.user_id));
    team.iter()
        .map(|p| mention(p.user_id))
        .collect::<Vec<_>>()
        .join("\n")
}

fn status_label(status: &str) -> &str {
    match status {
        "signup" => "inscrição",
        "running" => "em andamento",
        "voting" => "votação",
        "live" => "ao vivo",
        "ended" => "encerrado",
        "cancelled" => "cancelado",
        "cancelled_signup" => "inscrição cancelada",
        "cancelled_running" => "cancelado em andamento",
        "completed" => "encerrada",
        _ => status,
    }
}

/// The ranking by points, then MVPs, then fewer matches played, then wins; gold, silver and
/// bronze for the top three places.
pub fn trophy_lines(players: &[PlayerRow], stats: &HashMap<i64, PlayerStats>) -> String {
    let standings: Vec<Standing> = players
        .iter()
        .map(|p| {
            let stats = stats.get(&p.user_id).copied().unwrap_or_default();
            Standing {
                user_id: p.user_id,
                points: p.points,
                matches: p.matches_played,
                mvps: stats.mvps,
                wins: stats.wins,
            }
        })
        .collect();
    ranking::rank(&standings)
        .into_iter()
        .map(|(s, place)| {
            let medal = match place {
                1 => "🥇 ",
                2 => "🥈 ",
                3 => "🥉 ",
                _ => "",
            };
            let mvp = match s.mvps {
                0 => String::new(),
                1 => " · 1 MVP".to_string(),
                n => format!(" · {n} MVPs"),
            };
            format!("{medal}{} — **{}** pts{mvp}", mention(s.user_id), s.points)
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn footer(camp_id: &str) -> CreateEmbedFooter {
    CreateEmbedFooter::new(format!("Camp {camp_id}"))
}

pub fn signup_embed(state: &CampState) -> CreateEmbed {
    let mut players: Vec<&PlayerRow> = state.players.iter().collect();
    players.sort_by_key(|p| p.user_id);
    let roster = if players.is_empty() {
        "_vazio_".to_string()
    } else {
        players
            .iter()
            .map(|p| mention(p.user_id))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let ss_rank = state.players.iter().filter(|p| p.ss_rank).count();
    let s_rank = state.players.iter().filter(|p| p.s_rank).count();
    CreateEmbed::new()
        .title("Elenco do camp de Deadlock")
        .description(format!(
            "Inscrição aberta: {}/{} jogadores. Quando a fila começar, ela aparece aqui; dá para começar com quem já está e adicionar o resto depois.{}\nSS rank: **{ss_rank}** — capitães dos times, no máximo dois por time numa partida. S rank: **{s_rank}**. A fila começa com os dois divididos por igual entre os times.\nFunções: a fila começa com elas espalhadas, e cada time de uma partida recebe uma de cada, quando dá.",
            state.players.len(),
            state.camp.target_size,
            match state.camp.layout().match_size {
                2 => " Este é um camp de teste 1v1 (duas partidas ao mesmo tempo).",
                4 => " Este é um camp de teste 2v2.",
                _ => "",
            }
        ))
        .field("Jogadores", roster, false)
        .footer(footer(&state.camp.id))
}

fn queued_players(state: &CampState) -> Vec<&PlayerRow> {
    let mut q: Vec<&PlayerRow> = state
        .players
        .iter()
        .filter(|p| p.location == "queued")
        .collect();
    q.sort_by_key(|p| p.queue_position.unwrap_or(i64::MAX));
    q
}

/// `away`: the camp has check-in and they aren't in, so matches skip them.
fn queue_line(index: usize, player: &PlayerRow, up_next: bool, away: bool) -> String {
    format!(
        "`{:>2}.` {} {} ({} {}, {} pts){}",
        index + 1,
        if up_next { "→" } else { " " },
        mention(player.user_id),
        player.matches_played,
        if player.matches_played == 1 { "partida" } else { "partidas" },
        player.points,
        if away { " · fora da fila" } else { "" }
    )
}

/// Discord embed fields are capped at 1024 characters.
fn pack_field_chunks(lines: &[String]) -> Vec<String> {
    let mut chunks = Vec::new();
    let mut current = String::new();
    for line in lines {
        let extra = if current.is_empty() { 0 } else { 1 };
        if !current.is_empty() && current.len() + extra + line.len() > 1024 {
            chunks.push(std::mem::take(&mut current));
        }
        if !current.is_empty() {
            current.push('\n');
        }
        current.push_str(line);
    }
    if !current.is_empty() {
        chunks.push(current);
    }
    chunks
}

/// `up_next`: who the next match would take (`db::up_next`).
pub fn board_embed(state: &CampState, up_next: &[i64]) -> CreateEmbed {
    let queue = queued_players(state);
    let picking = if state.camp.finals {
        format!(
            "**Final:** cada partida é jogada pelos {} primeiros do ranking (pontos, depois MVPs, menos partidas e mais vitórias). **→** indica quem joga a próxima.",
            state.camp.layout().match_size
        )
    } else {
        "Os próximos times saem da fila quando um admin cria a partida, quem jogou menos partidas no camp primeiro. **→** indica quem entra no próximo sorteio.".to_string()
    };
    let picking = match state.camp.checkin_channel_id {
        Some(channel) => format!(
            "{picking}\nSó entra em partida quem clicou em **Entrar na fila** em <#{channel}>; quem está *fora da fila* espera a vez sem perder o lugar."
        ),
        None => picking,
    };
    let mut embed = CreateEmbed::new()
        .title(format!("Camp de Deadlock {}", state.camp.id))
        .description(format!(
            "Partidas jogadas: **{}** · Elenco: **{}**{}\n{picking}",
            state.camp.match_count,
            state.active_players().count(),
            match state.players.iter().filter(|p| p.removed).count() {
                0 => String::new(),
                1 => " (1 removido)".to_string(),
                n => format!(" ({n} removidos)"),
            }
        ))
        .footer(footer(&state.camp.id));
    if queue.is_empty() {
        embed = embed.field("Fila", "_vazia_", false);
    } else {
        let lines: Vec<String> = queue
            .iter()
            .enumerate()
            .map(|(i, p)| queue_line(i, p, up_next.contains(&p.user_id), !state.pickable(p)))
            .collect();
        for (i, chunk) in pack_field_chunks(&lines).into_iter().enumerate() {
            let name = if i == 0 {
                "Fila".to_string()
            } else {
                format!("Fila ({})", i + 1)
            };
            embed = embed.field(name, chunk, false);
        }
    }
    for open in &state.open_matches {
        embed = embed.field(
            format!(
                "{} ({})",
                if open.row.is_final {
                    "Partida final".to_string()
                } else {
                    format!("Partida {}", open.row.slot)
                },
                status_label(&open.row.status)
            ),
            match_field(state, open),
            false,
        );
    }
    embed
}

/// Where a checked-in player is, after their name on the check-in message.
fn checkin_place(state: &CampState, player: &PlayerRow) -> String {
    let in_match = state
        .open_matches
        .iter()
        .find(|m| m.players.iter().any(|p| p.user_id == player.user_id));
    match in_match {
        Some(m) if m.row.is_final => " · na partida final".to_string(),
        Some(m) => format!(" · na partida {}", m.row.slot),
        None => String::new(),
    }
}

/// The check-in message: who is in, and the buttons to get in and out. Plain names, no
/// category or role.
pub fn checkin_embed(state: &CampState) -> CreateEmbed {
    let open = matches!(state.camp.status.as_str(), "signup" | "running");
    let embed = CreateEmbed::new()
        .title(format!("Fila do camp {}", state.camp.id))
        .footer(footer(&state.camp.id));
    if !open {
        return embed.description(format!(
            "O camp está {}. A fila fechou.",
            status_label(&state.camp.status)
        ));
    }
    let active: Vec<&PlayerRow> = state.active_players().collect();
    let checked: Vec<&PlayerRow> = active.iter().copied().filter(|p| p.checked_in).collect();
    let out = active.len() - checked.len();
    let mut embed = embed.description(format!(
        "Clique em **Entrar na fila** quando estiver pronto para jogar e em **Sair da fila** se precisar parar. As partidas só sorteiam quem está na fila; quem sai não perde o lugar nem os pontos.\nSó quem está no elenco do camp pode clicar.\n\nNa fila: **{}** · Fora: **{out}**",
        checked.len()
    ));
    if checked.is_empty() {
        return embed.field("Na fila", "_ninguém ainda_", false);
    }
    let lines: Vec<String> = checked
        .iter()
        .map(|p| format!("{}{}", mention(p.user_id), checkin_place(state, p)))
        .collect();
    for (i, chunk) in pack_field_chunks(&lines).into_iter().enumerate() {
        let name = if i == 0 {
            format!("Na fila ({})", checked.len())
        } else {
            format!("Na fila ({})", i + 1)
        };
        embed = embed.field(name, chunk, false);
    }
    embed
}

/// Entrar na fila and Sair da fila, while the camp is in signup or running.
pub fn checkin_components(state: &CampState) -> Vec<CreateActionRow> {
    if !matches!(state.camp.status.as_str(), "signup" | "running") {
        return Vec::new();
    }
    vec![CreateActionRow::Buttons(vec![
        CreateButton::new(format!("queue_in:{}", state.camp.id))
            .label("Entrar na fila")
            .style(ButtonStyle::Success),
        CreateButton::new(format!("queue_out:{}", state.camp.id))
            .label("Sair da fila")
            .style(ButtonStyle::Secondary),
    ])]
}

fn teams_text(state: &CampState, players: &[MatchPlayerRow], party_code: Option<&str>) -> String {
    let mut text = format!(
        "**Hiddenking**\n{}\n**Archmother**\n{}",
        team_list(state, players, "hiddenking"),
        team_list(state, players, "archmother")
    );
    if let Some(code) = party_code.filter(|c| !c.is_empty()) {
        text.push_str(&format!("\nCódigo da party: `{code}`"));
    }
    text
}

fn match_field(state: &CampState, open: &OpenMatch) -> String {
    teams_text(state, &open.players, open.row.party_code.as_deref())
}

pub fn match_embed(state: &CampState, open: &OpenMatch) -> CreateEmbed {
    let refresh_votes = open.votes.iter().filter(|v| v.refresh).count();
    let keep = open.votes.len() - refresh_votes;
    let needed = state.camp.layout().refresh_votes;
    let voted = open.votes.len();
    let total = open.players.len();
    let mut desc = if open.row.status == "voting" {
        if open.row.draft_started() {
            "Draft iniciado. Depois, um admin inicia a partida.".to_string()
        } else if open.row.refreshed_by_admin {
            "Times sorteados de novo por um admin. Um admin pode iniciar o draft.".to_string()
        } else if open.row.vote_closed_by_admin {
            format!(
                "Votação encerrada por um admin — times mantidos ({voted}/{total} votaram). Um admin pode iniciar o draft."
            )
        } else if open.row.refresh_used && !open.votes.is_empty() {
            format!(
                "Votação encerrada — times mantidos ({voted}/{total}). Um admin pode iniciar o draft."
            )
        } else if open.row.refresh_used {
            "Times atualizados. Um admin pode iniciar o draft.".to_string()
        } else {
            let refresh = if open.row.is_final {
                format!("**Refresh** com {needed} votos, de qualquer time, sorteia times novos com os mesmos jogadores.")
            } else {
                format!("**Refresh** com {needed} votos, de qualquer time, sorteia times novos e pode trazer da fila quem jogou menos partidas.")
            };
            format!(
                "{refresh}\nRefresh: **{refresh_votes}/{needed}** · Manter times: **{keep}** · Votos: **{voted}/{total}**"
            )
        }
    } else {
        "Partida ao vivo. Entre com o código da party e escolha os heróis no Deadlock.".to_string()
    };
    let points = open.row.points();
    desc.push_str(&format!(
        "\n\nVale **{}** para quem vencer e **{}** para quem perder.",
        points_label(points.win),
        points_label(points.loss)
    ));
    if let Some(url) = &open.row.draft_url {
        desc.push_str(&format!("\n\n**Assistir ao draft:** {url}"));
    }
    if let Some(code) = &open.row.party_code {
        desc.push_str(&format!("\n\n**Código da party:** `{code}`"));
    }
    CreateEmbed::new()
        .title(if open.row.is_final {
            format!("Partida final · ID {} · Camp {}", open.row.id, state.camp.id)
        } else {
            format!(
                "Partida {} · ID {} · Camp {}",
                open.row.slot, open.row.id, state.camp.id
            )
        })
        .description(desc)
        .field("Hiddenking", team_list(state, &open.players, "hiddenking"), true)
        .field("Archmother", team_list(state, &open.players, "archmother"), true)
        .footer(footer(&state.camp.id))
}

fn captain_link_button(state: &CampState, open: &OpenMatch) -> CreateButton {
    CreateButton::new(format!("captain_link:{}:{}", state.camp.id, open.row.id))
        .label(CAPTAIN_LINK_LABEL)
        .emoji('👑')
        .style(ButtonStyle::Secondary)
}

/// The refresh vote while it's open, and the captains' draft link once the draft exists.
pub fn match_components(state: &CampState, open: &OpenMatch) -> Vec<CreateActionRow> {
    let mut buttons = Vec::new();
    if open.row.status == "voting" && !open.row.refresh_used {
        buttons.push(
            CreateButton::new(format!("refresh:{}:{}", state.camp.id, open.row.id))
                .label("Refresh")
                .style(ButtonStyle::Primary),
        );
        buttons.push(
            CreateButton::new(format!("no_refresh:{}:{}", state.camp.id, open.row.id))
                .label("Manter times")
                .style(ButtonStyle::Secondary),
        );
    }
    if open.row.draft_url.is_some() {
        buttons.push(captain_link_button(state, open));
    }
    if buttons.is_empty() {
        Vec::new()
    } else {
        vec![CreateActionRow::Buttons(buttons)]
    }
}

/// What a result gives: `+1 ponto para esse time.`, or with the losers' points when there are any.
pub fn result_points(points: MatchPoints) -> String {
    let win = format!("+{}", points_label(points.win));
    if points.loss == 0 {
        format!("{win} para esse time.")
    } else {
        format!("{win} para esse time e +{} para quem perdeu.", points_label(points.loss))
    }
}

/// `1 ponto`, `3 pontos`.
pub fn points_label(points: i64) -> String {
    if points == 1 {
        "1 ponto".to_string()
    } else {
        format!("{points} pontos")
    }
}

pub fn winner_label(side: &str) -> &'static str {
    if side == "hiddenking" {
        "Hiddenking"
    } else {
        "Archmother"
    }
}

fn completed_match_description(camp_id: &str, match_id: &str, party_code: Option<&str>) -> String {
    let mut desc = format!("Camp `{camp_id}`\nID da partida: `{match_id}`");
    if let Some(code) = party_code.filter(|c| !c.is_empty()) {
        desc.push_str(&format!("\n**Código da party:** `{code}`"));
    }
    desc
}

pub fn completed_match_embed(
    camp_id: &str,
    match_id: &str,
    winner_side: &str,
    is_final: bool,
    party_code: Option<&str>,
    mvp_user_id: Option<i64>,
) -> CreateEmbed {
    let winner = winner_label(winner_side);
    let title = if is_final {
        format!("{winner} venceu · Partida final")
    } else {
        format!("{winner} venceu")
    };
    let mut desc = completed_match_description(camp_id, match_id, party_code);
    if let Some(mvp) = mvp_user_id {
        desc.push_str(&format!("\n**MVP:** {}", mention(mvp)));
    }
    CreateEmbed::new()
        .title(title)
        .description(desc)
        .footer(footer(camp_id))
}

/// The message of a match an admin cancelled before it ended.
pub fn cancelled_match_embed(camp_id: &str, match_id: &str, is_final: bool) -> CreateEmbed {
    CreateEmbed::new()
        .title(if is_final { "Partida final cancelada" } else { "Partida cancelada" })
        .description(format!(
            "Um admin cancelou a partida `{match_id}`. Os jogadores voltaram para a fila nos lugares de antes."
        ))
        .footer(footer(camp_id))
}

pub fn standings_embed(
    camp_id: &str,
    match_count: i64,
    players: &[PlayerRow],
    stats: &HashMap<i64, PlayerStats>,
) -> CreateEmbed {
    CreateEmbed::new()
        .title(format!("Ranking do camp {camp_id}"))
        .description(format!(
            "Partidas jogadas: **{match_count}**\nEmpates em pontos são desfeitos pelo número de MVPs, depois por quem jogou menos partidas, depois por quem venceu mais."
        ))
        .field("Colocação", trophy_lines(players, stats), false)
        .footer(footer(camp_id))
}
