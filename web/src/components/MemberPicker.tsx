import { useEffect, useState } from 'react';

import { api, type Channel, type MemberResult } from '../api';
import { remember, remembered } from '../usePolling';

export function Avatar({ url, name }: { url?: string; name: string }) {
  if (url) return <img className="avatar" src={url} alt="" width={28} height={28} />;
  return (
    <span className="avatar avatar-initial" aria-hidden="true">
      {name.charAt(0).toUpperCase()}
    </span>
  );
}

/** Lowercase without accents, so "fumaca" finds "fumaça". */
export function folded(text: string): string {
  return text.normalize('NFD').replace(/\p{Diacritic}/gu, '').toLowerCase();
}

/** The most members the list shows at once; typing narrows it. */
const SHOWN = 50;

type ServerMember = MemberResult & { folded: string };

/** The server's members, sorted by name, and its Discord roles, loaded once per server. */
export function useMembers(guildId: string): {
  members: ServerMember[] | null;
  roles: Channel[];
  error: string | null;
} {
  const [members, setMembers] = useState<ServerMember[] | null>(null);
  const [roles, setRoles] = useState<Channel[]>([]);
  const [error, setError] = useState<string | null>(null);
  useEffect(() => {
    let cancelled = false;
    setMembers(null);
    setRoles([]);
    setError(null);
    api
      .members(guildId)
      .then((found) => {
        if (cancelled) return;
        const sorted = found.members
          .map((m) => ({ ...m, folded: folded(m.name) }))
          .sort((a, b) => a.name.localeCompare(b.name, 'pt-BR', { sensitivity: 'base' }));
        setMembers(sorted);
        setRoles(found.roles);
      })
      .catch((e: Error) => !cancelled && setError(e.message));
    return () => {
      cancelled = true;
    };
  }, [guildId]);
  return { members, roles, error };
}

/** No role filter: every member. */
const ANY_ROLE = 'all';

/**
 * The role the list is filtered by: the last one picked on this server, else a role named like
 * "player" or "jogador", else every member.
 */
function useRoleFilter(guildId: string, roles: Channel[]): [string, (role: string) => void] {
  const key = `member-role.${guildId}`;
  const [picked, setPicked] = useState<string | null>(() => remembered(key));
  useEffect(() => setPicked(remembered(key)), [key]);
  const pick = (role: string) => {
    setPicked(role);
    remember(key, role);
  };
  if (picked === ANY_ROLE || (picked && roles.some((r) => r.id === picked))) return [picked, pick];
  const player = roles.find((r) => /player|jogador/.test(folded(r.name)));
  return [player?.id ?? ANY_ROLE, pick];
}

/** Finds server members by name to add them to a list: a camp's roster or a selection. */
export function MemberPicker({
  guildId,
  taken,
  full,
  busy = false,
  inVoice,
  label,
  onAdd,
}: {
  guildId: string;
  /** Already on the list, so not offered. */
  taken: Set<string>;
  /** No room left: the buttons are off. */
  full: boolean;
  busy?: boolean;
  /** In the Queue voice channel right now. */
  inVoice?: Set<string>;
  label: string;
  onAdd: (member: MemberResult) => void;
}) {
  const [query, setQuery] = useState('');
  const { members, roles, error } = useMembers(guildId);
  const [role, setRole] = useRoleFilter(guildId, roles);
  const q = folded(query.trim());
  const available = members?.filter((m) => !taken.has(m.id)) ?? [];
  const withRole = role === ANY_ROLE ? available : available.filter((m) => m.roles.includes(role));
  const matching = q ? withRole.filter((m) => m.folded.includes(q)) : withRole;
  const roleName = roles.find((r) => r.id === role)?.name;
  const id = `member-search-${label.length}`;

  return (
    <div className="field">
      <label htmlFor={id}>{label}</label>
      <div className="filters member-filters">
        <input
          id={id}
          type="search"
          className="input"
          placeholder="Filtrar por nome"
          autoComplete="off"
          value={query}
          onChange={(e) => setQuery(e.target.value)}
        />
        {roles.length > 0 && (
          <select
            className="input"
            aria-label="Cargo no Discord"
            value={role}
            onChange={(e) => setRole(e.target.value)}
          >
            <option value={ANY_ROLE}>Todos os membros</option>
            {roles.map((r) => (
              <option key={r.id} value={r.id}>
                Só com o cargo @{r.name}
              </option>
            ))}
          </select>
        )}
      </div>
      {error ? (
        <p className="error small">{error}</p>
      ) : members === null ? (
        <p className="muted small">Carregando membros do servidor…</p>
      ) : available.length === 0 ? (
        <p className="muted small">Todos os membros do servidor já estão na lista.</p>
      ) : withRole.length === 0 ? (
        <p className="muted small">Ninguém com o cargo @{roleName} fora da lista.</p>
      ) : matching.length === 0 ? (
        <p className="muted small">
          {roleName ? `Ninguém com o cargo @${roleName} e esse nome fora da lista.` : 'Ninguém fora da lista com esse nome.'}
        </p>
      ) : (
        <>
          <ul className="search-results" aria-label="Membros do servidor fora da lista">
            {matching.slice(0, SHOWN).map((m) => (
              <li key={m.id} className="search-result">
                <Avatar url={m.avatar_url} name={m.name} />
                <span className="ellipsis">{m.name}</span>
                {inVoice?.has(m.id) && <span className="muted small">em voz: Queue</span>}
                <button
                  type="button"
                  className="button button-primary button-small row-end"
                  disabled={busy || full}
                  title={full ? 'A lista está completa.' : undefined}
                  onClick={() => onAdd(m)}
                >
                  Adicionar
                </button>
              </li>
            ))}
          </ul>
          {matching.length > SHOWN && (
            <p className="muted small">
              Mostrando {SHOWN} de {matching.length}. Digite para filtrar.
            </p>
          )}
        </>
      )}
    </div>
  );
}
