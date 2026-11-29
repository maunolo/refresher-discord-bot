import { createContext, useContext } from 'react';

import type { Camp, CampAction, Match } from './api';
import { matchName, readyCount } from './camp';

/** A question asked before an action, shown in the page's confirm dialog. */
export interface Confirm {
  title: string;
  /** What will happen. */
  message: string;
  /** A second, quieter line: what stays, what can be undone. */
  note?: string;
  /** The confirm button: the action itself, e.g. "Encerrar camp". */
  action: string;
  /** `danger` for what can't be undone; a team color for its winner. Default `primary`. */
  tone?: 'primary' | 'danger' | 'hiddenking' | 'archmother';
}

export interface RunOptions {
  /** Ask first. */
  confirm?: Confirm;
  /** Act on this camp instead of the one on screen. */
  campId?: string;
  /** Shown for a few seconds after the action works, when the page itself wouldn't show it. */
  success?: string;
  /** Called with the camp after the action. */
  then?: (camp: Camp) => void;
}

export interface Actions {
  /** Runs an action through the bot. One at a time. */
  run: (action: CampAction, options?: RunOptions) => void;
  /** An action is running; buttons wait for it. */
  busy: boolean;
}

export const ActionsContext = createContext<Actions>({ run: () => {}, busy: true });

export function useActions(): Actions {
  return useContext(ActionsContext);
}

/** Before an admin ends a refresh vote early. */
export function confirmCloseVote(match: Match): Confirm {
  const missing = match.players.length - match.votes.length;
  return {
    title: `Encerrar a votação da ${matchName(match)}?`,
    message: `Os times ficam como estão e o draft libera. ${missing === 1 ? 'Falta 1 voto.' : `Faltam ${missing} votos.`}`,
    note: 'Os botões de voto somem da mensagem da partida no Discord.',
    action: 'Encerrar e manter times',
  };
}

/** Before an admin ends a refresh vote early by re-sorting the teams. */
export function confirmRefreshTeams(match: Match): Confirm {
  const queue = match.is_final
    ? ''
    : ' Quem estava esperando fica; as outras vagas são sorteadas entre a partida e quem está na fila sem mais partidas seguidas. Quem perder a vaga volta para o começo da fila.';
  return {
    title: `Sortear os times da ${matchName(match)} de novo?`,
    message: `A votação acaba e os times são sorteados de novo, com os S rank divididos entre os times e capitães escolhidos de novo.${queue} O draft libera em seguida.`,
    note: 'Os votos dados até agora são descartados, e a partida não tem outro refresh.',
    action: 'Sortear de novo',
  };
}

/** Before an admin cancels an open match. */
export function confirmCancelMatch(camp: Camp, match: Match): Confirm {
  const removed = match.players.filter((p) => camp.players.some((c) => c.user_id === p.user_id && c.removed)).length;
  const out =
    removed === 0 ? '' : removed === 1 ? ', menos o jogador removido do camp' : `, menos os ${removed} removidos do camp`;
  return {
    title: `Cancelar a ${matchName(match)}?`,
    message: `A partida é apagada e os jogadores voltam para a fila nos lugares em que estavam antes dela${out}. Ninguém ganha pontos.`,
    note: 'A mensagem da partida no Discord passa a dizer que ela foi cancelada, e quem estiver em voz vai para o canal Queue. Não dá para desfazer.',
    action: 'Cancelar partida',
    tone: 'danger',
  };
}

/** Why "Criar partida" is off, in the bot's words. */
export function createMatchBlocked(camp: Camp): string | undefined {
  if (camp.can_create_match) return undefined;
  if (camp.status !== 'running') return 'O camp não está em andamento.';
  if (camp.finals) {
    return camp.open_matches.length > 0
      ? 'Na final, uma partida por vez: termine a partida aberta antes.'
      : camp.checkin
        ? `A final precisa de ${camp.match_size} jogadores no camp que clicaram em Entrar na fila.`
        : `A final precisa de ${camp.match_size} jogadores no camp.`;
  }
  if (camp.open_matches.length >= 2) return 'As duas vagas de partida estão ocupadas.';
  if (camp.checkin) {
    return `Precisa de ${camp.match_size} jogadores na fila que clicaram em Entrar na fila; tem ${readyCount(camp)}.`;
  }
  return `Precisa de ${camp.match_size} jogadores na fila.`;
}

/** Why "Entrar na final" is off. */
export function enterFinalsBlocked(camp: Camp): string | undefined {
  if (camp.can_enter_finals) return undefined;
  if (camp.match_count < 1) return 'Jogue pelo menos uma partida antes da final.';
  return `A final precisa de ${camp.match_size} jogadores no camp.`;
}

/** Before the camp enters its finals. */
export function confirmEnterFinals(camp: Camp): Confirm {
  const open = camp.open_matches.length;
  return {
    title: 'Entrar na final?',
    message: `A partir de agora, cada partida criada é jogada pelos ${camp.match_size} primeiros do ranking (pontos, depois MVPs), em times equilibrados por pontos, e não pela fila. Uma partida por vez, quantas quiserem.`,
    note: `${
      open === 0 ? '' : open === 1 ? 'A partida aberta continua normal. ' : 'As partidas abertas continuam normais. '
    }O bot anuncia a final no canal do camp. Dá para sair da final enquanto não houver uma partida dela aberta.`,
    action: 'Entrar na final',
  };
}

/** Before the camp leaves its finals, back to matches from the queue. */
export function confirmLeaveFinals(): Confirm {
  return {
    title: 'Sair da final?',
    message: 'As próximas partidas voltam a sair da fila, como antes da final.',
    note: 'As partidas da final já jogadas continuam valendo. O bot avisa no canal do camp.',
    action: 'Sair da final',
  };
}
