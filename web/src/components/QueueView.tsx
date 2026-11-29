import { useState, type DragEvent } from 'react';

import { useActions } from '../actions';
import type { Camp } from '../api';
import { matchesWord, pickable, playerById, playerName, points, queuedPlayers, readyCount } from '../camp';
import { routeHref } from '../route';
import { AwayChip, DiscordLink, RoleChip, RankChip } from './common';
import { ArrowDownIcon, ArrowUpIcon, GripIcon, ToTopIcon } from './Icons';

function sameMembers(a: string[], b: string[]): boolean {
  if (a.length !== b.length) return false;
  const set = new Set(a);
  return b.every((id) => set.has(id));
}

function moved(order: string[], from: number, to: number): string[] {
  const next = [...order];
  const [id] = next.splice(from, 1);
  next.splice(to, 0, id);
  return next;
}

/**
 * The camp's check-in message in Discord (Entrar na fila / Sair da fila): posting it, again, or
 * turning it off. With it, matches only take players who are in.
 */
function CheckinCard({ camp }: { camp: Camp }) {
  const { run, busy } = useActions();
  const active = camp.players.filter((p) => !p.removed);
  const inCount = active.filter((p) => p.checked_in).length;
  return (
    <section className="card" aria-labelledby="checkin-title">
      <div className="card-head">
        <h2 id="checkin-title" className="small-title">
          Entrar na fila, no Discord
        </h2>
        <span className={camp.checkin ? 'pill pill-running' : 'pill pill-muted'}>
          {camp.checkin ? 'Ligado' : 'Desligado'}
        </span>
      </div>
      {camp.checkin ? (
        <>
          <p className="muted small">
            As partidas só sorteiam quem clicou em Entrar na fila. Na fila: <strong>{inCount}</strong> de {active.length}.
            Quem está fora não perde o lugar nem os pontos.
          </p>
          <DiscordLink url={camp.checkin.discord_url} label="Abrir a mensagem da fila" />
          <div className="inline-actions">
            <button
              type="button"
              className="button button-small button-ghost"
              disabled={busy || camp.checkin_channel_id === null}
              title={camp.checkin_channel_id === null ? 'Escolha o canal da fila em Configurações.' : undefined}
              onClick={() => run({ type: 'post_checkin' }, { success: 'Mensagem da fila postada de novo.' })}
            >
              Postar de novo
            </button>
            <button
              type="button"
              className="button button-small button-ghost"
              disabled={busy}
              onClick={() =>
                run(
                  { type: 'stop_checkin' },
                  {
                    confirm: {
                      title: 'Desligar a fila do Discord?',
                      message: 'O bot apaga a mensagem da fila, e as partidas voltam a sortear todo mundo que está na fila.',
                      note: 'Quem estava dentro ou fora fica guardado só até ligar de novo: ao ligar, todos começam fora, menos quem estiver em partida.',
                      action: 'Desligar',
                    },
                  },
                )
              }
            >
              Desligar
            </button>
          </div>
        </>
      ) : camp.checkin_channel_id === null ? (
        <p className="muted small">
          Escolha o canal da fila em <a href={routeHref('settings')}>Configurações</a>: o bot posta lá uma mensagem com
          Entrar na fila e Sair da fila, e as partidas passam a sortear só quem entrou.
        </p>
      ) : (
        <>
          <p className="muted small">
            O bot posta no canal da fila uma mensagem com Entrar na fila e Sair da fila. A partir daí, as partidas só
            sorteiam quem clicar em Entrar na fila.
          </p>
          <div className="inline-actions">
            <button
              type="button"
              className="button button-small button-primary"
              disabled={busy}
              onClick={() =>
                run(
                  { type: 'post_checkin' },
                  {
                    confirm: {
                      title: 'Postar a mensagem da fila?',
                      message:
                        'A partir de agora, as partidas só sorteiam quem clicar em Entrar na fila. Quem está em partida já começa na fila; os outros precisam clicar.',
                      note: 'O bot avisa no canal do camp. Dá para desligar depois.',
                      action: 'Postar mensagem',
                    },
                  },
                )
              }
            >
              Postar mensagem da fila
            </button>
          </div>
        </>
      )}
    </section>
  );
}

/** The queue in order, with ↑ ↓ and drag to change it. Changes stay on the page until saved. */
export function QueueView({ camp }: { camp: Camp }) {
  const { run, busy } = useActions();
  const serverOrder = queuedPlayers(camp).map((p) => p.user_id);
  const [draft, setDraft] = useState<string[] | null>(null);
  const [dragged, setDragged] = useState<string | null>(null);
  const [dropAt, setDropAt] = useState<number | null>(null);

  if (camp.status !== 'running') {
    return (
      <div className="stack">
        <section className="card empty-card">
          <h2>Sem fila agora</h2>
          <p className="muted small">
            {camp.status === 'signup'
              ? 'A fila começa quando um admin inicia a fila em Jogadores, com o elenco completo ou com o bastante para uma partida.'
              : 'A fila só existe com o camp em andamento.'}
          </p>
          {camp.status === 'signup' && (
            <a className="button button-primary" href={routeHref('players')}>
              Abrir Jogadores
            </a>
          )}
        </section>
        {camp.status === 'signup' && <CheckinCard camp={camp} />}
      </div>
    );
  }

  const order = draft ?? serverOrder;
  const editing = draft !== null && draft.join() !== serverOrder.join();
  // A match started or ended while editing: the saved order would drop or add someone.
  const stale = draft !== null && !sameMembers(draft, serverOrder);
  const upNext = new Set(camp.up_next);
  // In the finals, the top of the ranking plays: the queue's length doesn't matter.
  const missing = camp.match_size - (camp.finals ? camp.up_next.length : readyCount(camp));
  const move = (from: number, to: number) => {
    if (to < 0 || to >= order.length || from === to) return;
    setDraft(moved(order, from, to));
  };
  const save = () => run({ type: 'reorder_queue', user_ids: order }, { then: () => setDraft(null) });

  const onDragStart = (e: DragEvent, id: string) => {
    setDragged(id);
    e.dataTransfer.effectAllowed = 'move';
    e.dataTransfer.setData('text/plain', id);
  };
  const onDragOver = (e: DragEvent, index: number) => {
    if (!dragged) return;
    e.preventDefault();
    const box = e.currentTarget.getBoundingClientRect();
    setDropAt(e.clientY > box.top + box.height / 2 ? index + 1 : index);
  };
  const onDrop = (e: DragEvent) => {
    e.preventDefault();
    if (dragged !== null && dropAt !== null) {
      const from = order.indexOf(dragged);
      move(from, dropAt > from ? dropAt - 1 : dropAt);
    }
    setDragged(null);
    setDropAt(null);
  };

  return (
    <div className="split">
      <section className="split-main card" aria-labelledby="queue-page-title">
        <div className="card-head">
          <div className="title-row">
            <h1 id="queue-page-title" className="page-title">
              Fila
            </h1>
            <span className="mono muted small">
              {serverOrder.length} {serverOrder.length === 1 ? 'jogador' : 'jogadores'}
            </span>
          </div>
          <div className="inline-actions">
            {draft !== null && (
              <button type="button" className="button button-ghost" disabled={busy} onClick={() => setDraft(null)}>
                Descartar
              </button>
            )}
            <button
              type="button"
              className="button button-primary"
              disabled={busy || !editing || stale}
              onClick={save}
            >
              Salvar ordem
            </button>
          </div>
        </div>
        {stale ? (
          <p className="notice-inline" role="alert">
            A fila mudou enquanto você reordenava (uma partida começou ou terminou). Descarte e reordene de novo.
          </p>
        ) : editing ? (
          <p className="muted small" role="status">
            Ordem alterada, ainda não salva. O Discord só muda quando você salvar.
          </p>
        ) : (
          <p className="muted small">
            {camp.finals
              ? `Final: cada partida é jogada pelos ${camp.match_size} primeiros do ranking. Marcados com → jogam a próxima; a ordem da fila só desempata quem tem os mesmos pontos, MVPs, partidas e vitórias.`
              : missing > 0
                ? camp.checkin
                  ? `Uma partida precisa de ${camp.match_size} na fila que clicaram em Entrar na fila. Faltam ${missing}.`
                  : `Uma partida precisa de ${camp.match_size}. Faltam ${missing}; os próximos entram quando uma partida terminar.`
                : camp.checkin
                  ? 'Marcados com → entram na próxima partida: quem jogou menos partidas no camp, na ordem da fila, entre quem clicou em Entrar na fila.'
                  : 'Marcados com → entram na próxima partida: quem jogou menos partidas no camp, na ordem da fila.'}
          </p>
        )}
        {order.length === 0 ? (
          <p className="empty">Todo mundo está em partida.</p>
        ) : (
          <ol className="rows reorder" onDragLeave={() => setDropAt(null)}>
            {order.map((id, i) => {
              const player = playerById(camp, id);
              const name = playerName(camp, id);
              const classes = ['row', 'row-tall', 'reorder-row'];
              if (dragged === id) classes.push('reorder-dragging');
              if (dropAt === i) classes.push('reorder-drop-before');
              if (dropAt === i + 1 && i === order.length - 1) classes.push('reorder-drop-after');
              return (
                <li
                  key={id}
                  className={classes.join(' ')}
                  draggable={!busy}
                  onDragStart={(e) => onDragStart(e, id)}
                  onDragOver={(e) => onDragOver(e, i)}
                  onDrop={onDrop}
                  onDragEnd={() => {
                    setDragged(null);
                    setDropAt(null);
                  }}
                >
                  <span className="grip" aria-hidden="true">
                    <GripIcon size={16} />
                  </span>
                  <span className="mono faint small queue-pos">{String(i + 1).padStart(2, '0')}</span>
                  <span className="up-next" title={draft === null && missing <= 0 && upNext.has(id) ? 'Entra na próxima partida' : undefined}>
                    {draft === null && missing <= 0 && upNext.has(id) ? '→' : ''}
                  </span>
                  <span className="ellipsis">{name}</span>
                  {player && !pickable(camp, player) && <AwayChip />}
                  <RankChip player={player} />
                  <RoleChip role={player?.role ?? null} />
                  <span className="row-end muted small queue-seg">{matchesWord(player?.matches_played ?? 0)}</span>
                  <span className="mono small points">{points(player?.points ?? 0)}</span>
                  {camp.checkin && player && (
                    <button
                      type="button"
                      className="button button-small button-ghost"
                      disabled={busy}
                      title={player.checked_in ? 'Como se tivesse clicado em Sair da fila' : 'Como se tivesse clicado em Entrar na fila'}
                      onClick={() => run({ type: 'set_checked_in', user_id: id, checked_in: !player.checked_in })}
                    >
                      {player.checked_in ? 'Tirar' : 'Pôr na fila'}
                    </button>
                  )}
                  <span className="reorder-buttons">
                    <button
                      type="button"
                      className="icon-button"
                      aria-label={`Mover ${name} para o topo`}
                      title="Topo"
                      disabled={busy || i === 0}
                      onClick={() => move(i, 0)}
                    >
                      <ToTopIcon size={15} />
                    </button>
                    <button
                      type="button"
                      className="icon-button"
                      aria-label={`Subir ${name}`}
                      title="Subir"
                      disabled={busy || i === 0}
                      onClick={() => move(i, i - 1)}
                    >
                      <ArrowUpIcon size={15} />
                    </button>
                    <button
                      type="button"
                      className="icon-button"
                      aria-label={`Descer ${name}`}
                      title="Descer"
                      disabled={busy || i === order.length - 1}
                      onClick={() => move(i, i + 1)}
                    >
                      <ArrowDownIcon size={15} />
                    </button>
                  </span>
                </li>
              );
            })}
          </ol>
        )}
      </section>
      <aside className="split-aside">
        <CheckinCard camp={camp} />
        <section className="card" aria-labelledby="queue-rules-title">
          <h2 id="queue-rules-title">Como a fila anda</h2>
          <p className="muted small">
            A fila começa sorteada em times, com os SS e os S rank divididos por igual. Uma partida nova pega quem jogou
            menos partidas no camp, na ordem da fila entre quem jogou o mesmo tanto, com no máximo dois SS rank por time.
            Depois de cada resultado, a fila fica em ordem de partidas jogadas; entre iguais, quem estava esperando vai na
            frente, depois os vencedores e depois os perdedores.
          </p>
          <p className="muted small">
            Mude a ordem para dar a vez a quem precisa sair mais cedo. A ordem vale entre quem jogou o mesmo número de
            partidas: quem jogou menos entra antes de qualquer jeito.
          </p>
        </section>
        <section className="card card-dashed" aria-labelledby="queue-discord-title">
          <h2 id="queue-discord-title" className="small-title">
            No Discord
          </h2>
          <p className="muted small">A mensagem do camp mostra a fila em ordem. Ela é atualizada quando você salva.</p>
          <DiscordLink url={camp.discord_url} label="Abrir a mensagem da fila" />
        </section>
      </aside>
    </div>
  );
}
