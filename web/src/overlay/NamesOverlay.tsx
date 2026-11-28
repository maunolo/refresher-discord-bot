import type { Side } from '../api';
import { useNames } from './data';

/** Placeholders for `?demo=1`, to line the overlay up over the draft scene in OBS. */
const DEMO: Record<Side, string[]> = {
  hiddenking: ['Farinha', 'Kashi', 'Nokeimee', 'Drk34', 'Mauricio', 'Zé Grandão'],
  archmother: ['Ana', 'Bia', 'Caio', 'Duda', 'Edu', 'Fernandinha'],
};

/** The strip's width (overlay.css), shared by a team's names. */
const STRIP_PX = 780;

/** Smaller type for more names: 21px for six, up to 26px; a name still too long ends in "…". */
const fontPx = (count: number) => Math.min(26, Math.round(STRIP_PX / Math.max(count, 1) / 6.2));

function Strip({ side, names }: { side: Side; names: string[] }) {
  return (
    <ul
      className={`names-strip names-${side}`}
      style={{
        gridTemplateColumns: `repeat(${Math.max(names.length, 1)}, minmax(0, 1fr))`,
        fontSize: `${fontPx(names.length)}px`,
      }}
      aria-label={side === 'hiddenking' ? 'Hiddenking' : 'Archmother'}
    >
      {names.map((name, i) => (
        // Two players can share a name.
        <li key={`${i}-${name}`} className="names-name">
          {name}
        </li>
      ))}
    </ul>
  );
}

/**
 * The players of the match in slot `slot` (1 or 2), over the draft scene at 1920×1080: each team's
 * names in the dark band between its bans and its picks, Hiddenking on the left and Archmother on
 * the right. In alphabetical order, not by pick, since nobody knows yet who picks which hero.
 * Empty while the slot has no match.
 */
export function NamesOverlay({ token, slot, demo }: { token: string; slot: number; demo: boolean }) {
  const data = useNames(token, slot);
  const teams = demo
    ? (['hiddenking', 'archmother'] as const).map((side) => ({ side, names: DEMO[side] }))
    : (data?.teams ?? []);
  return (
    <div className="names-stage">
      {teams.map((team) => (
        <Strip key={`${data?.match_id ?? 'demo'}-${team.side}`} side={team.side} names={team.names} />
      ))}
    </div>
  );
}
