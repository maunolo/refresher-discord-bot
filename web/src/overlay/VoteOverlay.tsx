import { useEffect, useState } from 'react';

import type { Side } from '../api';
import { Avatar } from './Avatar';
import { useVotes, type OverlayPlayer, type OverlayVote } from './data';

const SIDE_LABEL: Record<Side, string> = { hiddenking: 'Hiddenking', archmother: 'Archmother' };

function matchName(vote: OverlayVote): string {
  return vote.is_final ? 'Partida final' : `Partida ${vote.slot}`;
}

function Player({ player }: { player: OverlayPlayer }) {
  return (
    <span className="ov-who">
      <Avatar name={player.name} url={player.avatar_url} />
      {player.captain && <span className="ov-crown">👑</span>}
      <span className="ov-name">{player.name}</span>
    </span>
  );
}

/** The Refresh votes toward `needed`, each in its side's color: Hiddenking's first. */
function Pips({ teams, needed }: { teams: OverlayVote['teams']; needed: number }) {
  const votes: Side[] = teams.flatMap((team) => Array.from({ length: team.refresh }, () => team.side));
  return (
    <div className="ov-pips" style={{ gridTemplateColumns: `repeat(${needed}, 1fr)` }}>
      {Array.from({ length: needed }, (_, i) => (
        <i key={i} className={votes[i] ? `on on-${votes[i]}` : undefined} />
      ))}
    </div>
  );
}

function OpenVote({ vote }: { vote: OverlayVote }) {
  return (
    <section className="ov-panel ov-vote">
      <header className="ov-top">
        <div>
          <div className="ov-label ov-jade">{matchName(vote)}</div>
          <h1>Votação de refresh</h1>
        </div>
        <span className="ov-pill">
          {vote.voted}/{vote.total} votaram
        </span>
      </header>
      <div className="ov-team-head">
        <span className="ov-label ov-jade">Refresh</span>
        <span className="ov-muted">
          <b className="ov-jade">{vote.refresh}</b>/{vote.needed}
        </span>
      </div>
      <Pips teams={vote.teams} needed={vote.needed} />
      <div className="ov-cols">
        {vote.teams.map((team) => (
          <div key={team.side}>
            <div className="ov-team-head">
              <span className={`ov-label ov-${team.side}`}>{SIDE_LABEL[team.side]}</span>
              <span className="ov-muted">
                Refresh <b className={`ov-${team.side}`}>{team.refresh}</b>
              </span>
            </div>
            {team.players.map((p) => (
              <div key={p.user_id} className="ov-row">
                <Player player={p} />
                {p.voted ? <span className="ov-ok">✓ votou</span> : <span className="ov-wait">aguardando</span>}
              </div>
            ))}
          </div>
        ))}
      </div>
      <footer className="ov-foot">
        <span>
          Manter times: <b>{vote.keep}</b>
        </span>
        <span className="ov-muted">
          {vote.needed === 1
            ? '1 voto Refresh sorteia times novos'
            : `${vote.needed} votos Refresh, somando os dois times, sorteiam times novos`}
        </span>
      </footer>
    </section>
  );
}

/**
 * The new teams after a refresh, with who came in from the queue, or the teams kept. `before` is
 * the vote last seen open on this page; without it, who came in isn't known.
 */
function Outcome({ vote, before }: { vote: OverlayVote; before: OverlayVote | null }) {
  const refreshed = vote.state === 'refreshed';
  const players = (v: OverlayVote) => v.teams.flatMap((t) => t.players);
  const wasIn = new Set(players(before ?? vote).map((p) => p.user_id));
  const isIn = new Set(players(vote).map((p) => p.user_id));
  const joined = players(vote).filter((p) => !wasIn.has(p.user_id));
  const left = before ? players(before).filter((p) => !isIn.has(p.user_id)) : [];
  return (
    <section className="ov-panel ov-vote">
      <header className="ov-top">
        <div>
          <div className="ov-label ov-jade">
            {matchName(vote)} · {refreshed ? 'Refresh aprovado' : 'Votação encerrada'}
          </div>
          <h1>{refreshed ? 'Times sorteados de novo' : 'Times mantidos'}</h1>
        </div>
      </header>
      <div className="ov-cols">
        {vote.teams.map((team) => (
          <div key={team.side}>
            <div className="ov-team-head">
              <span className={`ov-label ov-${team.side}`}>{SIDE_LABEL[team.side]}</span>
            </div>
            {team.players.map((p) => (
              <div key={p.user_id} className={wasIn.has(p.user_id) ? 'ov-row' : 'ov-row ov-new'}>
                <Player player={p} />
                {!wasIn.has(p.user_id) && <span className="ov-ok">da fila</span>}
              </div>
            ))}
          </div>
        ))}
      </div>
      <footer className="ov-foot">
        {!refreshed ? (
          <span>
            {vote.voted}/{vote.total} votaram · Manter times: <b>{vote.keep}</b>
          </span>
        ) : !before ? (
          <span>Times sorteados de novo pela votação.</span>
        ) : joined.length > 0 ? (
          <span>
            Entraram da fila: <b>{joined.map((p) => p.name).join(', ')}</b> · Voltaram para a fila:{' '}
            <b>{left.map((p) => p.name).join(', ')}</b>
          </span>
        ) : (
          <span>Os mesmos jogadores, em times novos.</span>
        )}
      </footer>
    </section>
  );
}

/**
 * The refresh votes of the server's camp for OBS: each slot's newest match, its vote open with who
 * has voted, then how it ended, until the next match in the slot. Nothing before the camp's first
 * match. `slot` keeps one match's vote only.
 */
export function VoteOverlay({ token, slot }: { token: string; slot: number | null }) {
  const votes = useVotes(token);
  /** Each listed match's vote as last seen open, to show who came in after a refresh. */
  const [before, setBefore] = useState<Record<string, OverlayVote>>({});

  useEffect(() => {
    if (votes === null) return;
    setBefore((seen) => {
      const next: Record<string, OverlayVote> = {};
      for (const vote of votes) {
        if (vote.state === 'open') next[vote.match_id] = vote;
        else if (seen[vote.match_id]) next[vote.match_id] = seen[vote.match_id];
      }
      return next;
    });
  }, [votes]);

  const shown = (votes ?? []).filter((v) => slot === null || v.slot === slot).sort((a, b) => a.slot - b.slot);

  return (
    <div className="ov">
      {shown.map((v) => (
        <div key={v.match_id}>
          {v.state === 'open' ? <OpenVote vote={v} /> : <Outcome vote={v} before={before[v.match_id] ?? null} />}
        </div>
      ))}
    </div>
  );
}
