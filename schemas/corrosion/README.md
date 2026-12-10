# Corrosion schema

Corrosion applies these declarative files from `db.schema_paths`, at startup and on `corrosion reload`. They are baked
into the `meshuptime-corrosion` image. The full rationale is in `docs/architecture/data-model.md` and ADR-0008. The
application schema version is `SCHEMA_VERSION` in `crates/storage-corrosion/src/schema.rs`.

## Rules (enforced by `crates/storage-corrosion/tests/schema_lint.rs`)

- Only `CREATE TABLE` and `CREATE INDEX` are allowed. Each table lives in its own file together with its indexes, and
  every index comes after its table. Files are applied in name order.
- Every table has an explicit, non-null `TEXT` primary key with application-generated ids.
- Every non-PK column is either `NOT NULL DEFAULT <literal>` or nullable.
- Types are `TEXT`, `INTEGER` and `REAL` only. Don't use BLOB: in Corrosion's JSON API it is indistinguishable from an
  array of numbers.
- Identifiers are lowercase and unquoted (upstream #625: quoted or mixed-case columns break subscriptions).
- Identifiers are never SQL keywords. Corrosion's parser re-renders keywords in upper case, so a column named `action`
  became `ACTION` in v1.0.0. `identifiers_are_not_sql_keywords` checks the whole manifest.
- Never use `UNIQUE`, `REFERENCES`, `CHECK` or `AUTOINCREMENT`.

## Changing the schema

- **Additive only.** You can add tables, add nullable or defaulted columns, and add or drop indexes.
- **Never change a column definition once it has shipped** (type, default, nullability). Corrosion refuses the change.
  Add a new column instead.
- **Never remove a table or column.** Corrosion silently keeps removed tables and refuses removed columns.

To ship a change:
1. Edit the file and update `REQUIRED` in `schema.rs`.
2. Bump `SCHEMA_VERSION`.
3. Run `cargo test -p meshuptime-storage-corrosion` and `cargo xtask test integration`. The live test checks that the
   real binary accepts the files, because Corrosion only *logs* schema errors and starts anyway.
4. Roll out using `docs/architecture/schema-rollout.md`:
   - first, ship the new schema to **every** node and do a rolling Corrosion restart;
   - then verify `schema_version` on `/api/v1/nodes`;
   - only then deploy app versions that write the new columns.

   Corrosion v1.0.0 can leave writes to a column it doesn't know yet unapplied until restart (upstream #620).
   Schemas 6 and 8 are the exceptions so far, safe only because of who writes the new columns or table: see
   "Schema 6" and "Schema 8" in `docs/architecture/schema-rollout.md`.
