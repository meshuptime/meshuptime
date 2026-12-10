import { featureColumns, featureNotes, featureRows, fields, states, type ComparisonRow } from '../data/comparison';

function table(headings: string[], rows: string[][]): string {
  const line = (values: string[]) => `| ${values.map((s) => s.replace(/\|/g, '\\|')).join(' | ')} |`;
  return [line(headings), line(headings.map(() => '---')), ...rows.map(line)].join('\n');
}

export function comparisonTable(rows: ComparisonRow[]): string {
  return table(['Product', ...fields.map((f) => f.label)], rows.map((row) => [row.name, ...fields.map((f) => row[f.key])]));
}

export function featureMatrix(site: URL | undefined): string {
  const key = Object.values(states).map((s) => `${s.mark} ${s.label}`).join(' · ');
  const rows = featureRows.map((row) => {
    const notes = featureNotes(row.features);
    const name = `[${row.name}](${new URL(`/compare/#${row.id}`, site).href})`;
    return [notes ? `${name} — ${notes}` : name, ...featureColumns.map((f) => states[row.features[f.key].state].mark)];
  });
  return `${key}\n\n${table(['Product', ...featureColumns.map((f) => f.label)], rows)}`;
}
