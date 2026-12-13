type NamedNode = { name: string } & ({ id: string } | { node_id: string })

const shortLabel = (name: string, id: string) => `${name} · ${id.slice(-8)}`

/** Index before filtering. The same ID can occur in multiple lists; only distinct IDs make a label ambiguous. */
export function nodeLabeler(nodes: readonly NamedNode[]) {
  const names = new Map<string, string>()
  const owners = new Map<string, string | null>()
  for (const node of nodes) {
    const id = 'id' in node ? node.id : node.node_id
    names.set(id, node.name)
    for (const label of [node.name, shortLabel(node.name, id)]) {
      if (!owners.has(label)) owners.set(label, id)
      else if (owners.get(label) !== id) owners.set(label, null)
    }
  }

  // Prefer the name reported in this row; a membership entry can predate a rename.
  return (id: string, name = names.get(id)) => {
    if (name == null || owners.get(name) !== null) return name
    const short = shortLabel(name, id)
    return owners.get(short) === null ? `${name} · ${id}` : short
  }
}
