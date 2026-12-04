import table from './names.json' with { type: 'json' };

const byId = new Map(table.map((entry) => [entry.id, entry]));

function lookup(id) {
  const entry = byId.get(id);
  if (!entry) throw new Error('unknown identity ID: ' + id);
  return entry;
}

export const productName = (id) => lookup(id).product;
export const originalName = (id) => lookup(id).original;
export const nameKind = (id) => lookup(id).kind;
export const namePairs = (kind) => table.filter((entry) => entry.kind === kind)
  .map(({ original, product }) => [original, product]);
