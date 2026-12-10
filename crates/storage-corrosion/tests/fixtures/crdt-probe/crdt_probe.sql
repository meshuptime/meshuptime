-- Fixture for `live_cluster.rs` `crdt_column_merge_characterization`: a row written by two
-- nodes, to show Corrosion's per-column merge (why ADR-0004 gives every row one writer).
CREATE TABLE crdt_probe (
    id TEXT NOT NULL PRIMARY KEY,
    a TEXT NOT NULL DEFAULT '',
    b TEXT NOT NULL DEFAULT '',
    c TEXT NOT NULL DEFAULT ''
);
