-- Config document identity (notification channels, status pages). Written once, never
-- deleted; the document itself lives in config_doc_events.
CREATE TABLE config_docs (
    doc_id TEXT NOT NULL PRIMARY KEY,
    doc_type TEXT NOT NULL DEFAULT '',
    created_at_ms INTEGER NOT NULL DEFAULT 0,
    created_by_node TEXT NOT NULL DEFAULT '',
    created_by_principal TEXT NOT NULL DEFAULT '',
    created_op_id TEXT NOT NULL DEFAULT ''
);

CREATE INDEX config_docs_by_type ON config_docs (doc_type, doc_id);
