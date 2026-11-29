-- Eigenaar: BE1. Uitgifte RS, schema v1. Dit bestand IS het schema uit SPEC.md §3.
-- Wijzigen na de eerste release = nieuwe migratie (0002_...), nooit dit bestand aanpassen.
-- Tijden: TEXT, UTC, ISO 8601 ('2026-11-22T10:15:00Z'). Datums: 'YYYY-MM-DD'. Booleans: INTEGER 0/1.
-- Pragma's (WAL, foreign_keys, busy_timeout, synchronous=FULL) zet db::connect per verbinding.

-- ---------- gebruikers en sessies ----------

CREATE TABLE users (
    id            INTEGER PRIMARY KEY,
    username      TEXT    NOT NULL UNIQUE COLLATE NOCASE CHECK (length(trim(username)) BETWEEN 1 AND 128),
    display_name  TEXT    NOT NULL DEFAULT '',
    role          TEXT    NOT NULL CHECK (role IN ('admin', 'issuer', 'readonly')),
    auth          TEXT    NOT NULL CHECK (auth IN ('ldap', 'local')),
    password_hash TEXT,                                   -- argon2id PHC-string, alleen bij auth = 'local'
    lang          TEXT,                                   -- NULL = installatiestandaard
    enabled       INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1)),
    created_at    TEXT    NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now')),
    last_login_at TEXT,
    CHECK ((auth = 'local') = (password_hash IS NOT NULL))
);

CREATE TABLE sessions (
    token_hash TEXT    PRIMARY KEY,                       -- sha256-hex van het cookie-token; het token zelf staat nergens
    user_id    INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    csrf_token TEXT    NOT NULL,
    created_at TEXT    NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now')),
    expires_at TEXT    NOT NULL
);
CREATE INDEX ix_sessions_expires ON sessions(expires_at);

CREATE TABLE settings (
    key        TEXT    PRIMARY KEY,
    value      TEXT    NOT NULL,                          -- bij is_secret = 1: hex(nonce || ciphertext), ChaCha20-Poly1305
    is_secret  INTEGER NOT NULL DEFAULT 0 CHECK (is_secret IN (0, 1)),
    updated_at TEXT    NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now'))
);

-- ---------- assettypes, eigen velden, assets ----------

CREATE TABLE asset_types (
    id          INTEGER PRIMARY KEY,
    name        TEXT    NOT NULL UNIQUE COLLATE NOCASE CHECK (length(trim(name)) > 0),
    builtin_key TEXT    UNIQUE,                           -- standaardtype: weergave via i18n 'asset_type.<builtin_key>'
    created_at  TEXT    NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now'))
);
INSERT INTO asset_types (name, builtin_key) VALUES
    ('Laptop', 'laptop'), ('Phone', 'phone'), ('Tablet', 'tablet'), ('Monitor', 'monitor'),
    ('Mouse', 'mouse'), ('Keyboard', 'keyboard'), ('Headset', 'headset'),
    ('Docking station', 'docking_station'), ('Charger', 'charger'), ('Other', 'other');

CREATE TABLE asset_type_fields (
    id            INTEGER PRIMARY KEY,
    asset_type_id INTEGER NOT NULL REFERENCES asset_types(id) ON DELETE CASCADE,
    key           TEXT    NOT NULL CHECK (key GLOB '[a-z]*' AND key NOT GLOB '*[^a-z0-9_]*'),
    label         TEXT    NOT NULL CHECK (length(trim(label)) > 0),
    kind          TEXT    NOT NULL CHECK (kind IN ('text', 'number', 'date', 'bool', 'select')),
    options       TEXT    NOT NULL DEFAULT '',            -- alleen bij 'select': één optie per regel
    required      INTEGER NOT NULL DEFAULT 0 CHECK (required IN (0, 1)),
    sort_order    INTEGER NOT NULL DEFAULT 0,
    UNIQUE (asset_type_id, key)
);

CREATE TABLE assets (
    id            INTEGER PRIMARY KEY,
    asset_type_id INTEGER NOT NULL REFERENCES asset_types(id) ON DELETE RESTRICT,
    brand         TEXT    NOT NULL DEFAULT '',
    model         TEXT    NOT NULL DEFAULT '',
    serial_number TEXT,                                   -- NULL = onbekend, nooit ''
    imei          TEXT,
    asset_tag     TEXT,
    purchase_date TEXT,
    status        TEXT    NOT NULL DEFAULT 'available'
                  CHECK (status IN ('available', 'issued', 'defective', 'retired', 'lost')),
    notes         TEXT    NOT NULL DEFAULT '',
    created_at    TEXT    NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now')),
    updated_at    TEXT    NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now')),
    CHECK (serial_number IS NULL OR length(trim(serial_number)) > 0),
    CHECK (imei IS NULL OR length(trim(imei)) > 0),
    CHECK (asset_tag IS NULL OR length(trim(asset_tag)) > 0),
    CHECK (purchase_date IS NULL OR purchase_date GLOB '[0-9][0-9][0-9][0-9]-[0-1][0-9]-[0-3][0-9]')
);
CREATE UNIQUE INDEX ux_assets_serial ON assets(serial_number COLLATE NOCASE) WHERE serial_number IS NOT NULL;
CREATE UNIQUE INDEX ux_assets_tag    ON assets(asset_tag COLLATE NOCASE)     WHERE asset_tag IS NOT NULL;
CREATE UNIQUE INDEX ux_assets_imei   ON assets(imei)                         WHERE imei IS NOT NULL;
CREATE INDEX ix_assets_type   ON assets(asset_type_id);
CREATE INDEX ix_assets_status ON assets(status);

CREATE TABLE asset_field_values (
    asset_id INTEGER NOT NULL REFERENCES assets(id) ON DELETE CASCADE,
    field_id INTEGER NOT NULL REFERENCES asset_type_fields(id) ON DELETE CASCADE,
    value    TEXT    NOT NULL,
    PRIMARY KEY (asset_id, field_id)
) WITHOUT ROWID;

-- ---------- medewerkers en sync ----------

CREATE TABLE employees (
    id              INTEGER PRIMARY KEY,
    source          TEXT    NOT NULL CHECK (source IN ('ldap', 'entra', 'manual')),
    external_id     TEXT,                                 -- AD objectGUID / Entra object-id; NULL bij 'manual'
    employee_number TEXT,                                 -- AD employeeID / Entra employeeId
    name            TEXT    NOT NULL CHECK (length(trim(name)) > 0),
    email           TEXT,
    department      TEXT,
    preferred_lang  TEXT,                                 -- uit de bron (preferredLanguage), bv. 'nl' of 'nl-NL'
    enabled         INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1)),
    removed_at      TEXT,                                 -- verdwenen uit de bron; nooit fysiek verwijderd door sync
    last_seen_at    TEXT,
    created_at      TEXT    NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now')),
    updated_at      TEXT    NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now')),
    CHECK ((source = 'manual') = (external_id IS NULL)),
    CHECK (external_id IS NULL OR length(external_id) > 0)
);
CREATE UNIQUE INDEX ux_employees_source_ext ON employees(source, external_id) WHERE external_id IS NOT NULL;
CREATE INDEX ix_employees_name  ON employees(name COLLATE NOCASE);
CREATE INDEX ix_employees_email ON employees(email COLLATE NOCASE);

CREATE TABLE sync_state (
    source      TEXT    PRIMARY KEY CHECK (source IN ('ldap', 'entra')),
    delta_link  TEXT,                                     -- Graph @odata.deltaLink (Entra); NULL = volgende run volledig
    last_run_at TEXT,
    last_ok_at  TEXT,
    last_error  TEXT,                                     -- zonder secrets
    last_count  INTEGER
);

-- ---------- overeenkomsten, briefpapier ----------

CREATE TABLE agreement_templates (
    id         INTEGER PRIMARY KEY,
    kind       TEXT    NOT NULL CHECK (kind IN ('issue', 'return')),
    lang       TEXT    NOT NULL CHECK (length(lang) BETWEEN 2 AND 8),
    name       TEXT    NOT NULL CHECK (length(trim(name)) > 0),
    body       TEXT    NOT NULL,                          -- Markdown-subset met {{placeholders}}, zie SPEC §8
    version    INTEGER NOT NULL CHECK (version >= 1),
    is_builtin INTEGER NOT NULL DEFAULT 0 CHECK (is_builtin IN (0, 1)),
    is_active  INTEGER NOT NULL DEFAULT 0 CHECK (is_active IN (0, 1)),
    created_at TEXT    NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now')),
    created_by INTEGER REFERENCES users(id) ON DELETE SET NULL,
    UNIQUE (kind, lang, name, version)
);
CREATE UNIQUE INDEX ux_agreement_active ON agreement_templates(kind, lang) WHERE is_active = 1;
-- Een versie is onveranderlijk; bewerken = nieuwe versie.
CREATE TRIGGER agreement_body_immutable BEFORE UPDATE OF kind, lang, name, body, version ON agreement_templates
BEGIN SELECT RAISE(ABORT, 'agreement_templates: versie is onveranderlijk'); END;

CREATE TABLE letterhead (
    kind        TEXT    PRIMARY KEY CHECK (kind IN ('first', 'continuation')),
    file_path   TEXT    NOT NULL,                         -- relatief t.o.v. data_dir
    sha256      TEXT    NOT NULL CHECK (length(sha256) = 64),
    uploaded_at TEXT    NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now')),
    uploaded_by INTEGER REFERENCES users(id) ON DELETE SET NULL
);

-- ---------- uitgifte en inname ----------

CREATE TABLE issues (
    id                    INTEGER PRIMARY KEY,
    reference             TEXT    NOT NULL UNIQUE,        -- bv. 'I-7F3A9C21', staat op de PDF
    employee_id           INTEGER NOT NULL REFERENCES employees(id) ON DELETE RESTRICT,
    issued_by             INTEGER REFERENCES users(id) ON DELETE SET NULL,
    issued_by_name        TEXT    NOT NULL,               -- vastgelegd op het moment van uitgifte
    issued_at             TEXT    NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now')),
    lang                  TEXT    NOT NULL,               -- taal van de overeenkomst
    source                TEXT    NOT NULL DEFAULT 'app' CHECK (source IN ('app', 'import')),
    agreement_template_id INTEGER REFERENCES agreement_templates(id) ON DELETE RESTRICT,
    note                  TEXT    NOT NULL DEFAULT '',
    CHECK ((source = 'app') = (agreement_template_id IS NOT NULL))
);
CREATE INDEX ix_issues_employee  ON issues(employee_id);
CREATE INDEX ix_issues_issued_at ON issues(issued_at);

CREATE TABLE issue_items (
    id          INTEGER PRIMARY KEY,
    issue_id    INTEGER NOT NULL REFERENCES issues(id) ON DELETE CASCADE,
    asset_id    INTEGER NOT NULL REFERENCES assets(id) ON DELETE RESTRICT,
    condition   TEXT    NOT NULL DEFAULT 'good' CHECK (condition IN ('good', 'damaged', 'defective')),
    note        TEXT    NOT NULL DEFAULT '',
    returned_at TEXT,                                     -- gezet door de inname, in dezelfde transactie
    UNIQUE (issue_id, asset_id)
);
-- Dubbele uitgifte onmogelijk: per asset hoogstens één openstaand uitgifte-item.
CREATE UNIQUE INDEX ux_issue_items_open_asset ON issue_items(asset_id) WHERE returned_at IS NULL;
CREATE INDEX ix_issue_items_asset ON issue_items(asset_id);

CREATE TABLE returns (
    id                    INTEGER PRIMARY KEY,
    reference             TEXT    NOT NULL UNIQUE,        -- bv. 'R-1B2C3D4E'
    employee_id           INTEGER NOT NULL REFERENCES employees(id) ON DELETE RESTRICT,
    received_by           INTEGER REFERENCES users(id) ON DELETE SET NULL,
    received_by_name      TEXT    NOT NULL,
    returned_at           TEXT    NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now')),
    lang                  TEXT    NOT NULL,
    agreement_template_id INTEGER NOT NULL REFERENCES agreement_templates(id) ON DELETE RESTRICT,
    note                  TEXT    NOT NULL DEFAULT ''
);
CREATE INDEX ix_returns_employee ON returns(employee_id);

CREATE TABLE return_items (
    id            INTEGER PRIMARY KEY,
    return_id     INTEGER NOT NULL REFERENCES returns(id) ON DELETE CASCADE,
    issue_item_id INTEGER NOT NULL UNIQUE REFERENCES issue_items(id) ON DELETE CASCADE,  -- één item wordt één keer ingenomen
    condition     TEXT    NOT NULL CHECK (condition IN ('good', 'damaged', 'defective', 'missing')),
    note          TEXT    NOT NULL DEFAULT ''
);

-- ---------- documenten ----------

CREATE TABLE documents (
    id          INTEGER PRIMARY KEY,
    issue_id    INTEGER UNIQUE REFERENCES issues(id)  ON DELETE CASCADE,
    return_id   INTEGER UNIQUE REFERENCES returns(id) ON DELETE CASCADE,
    file_path   TEXT    NOT NULL UNIQUE,                  -- relatief t.o.v. data_dir, bv. 'documents/2026/11/I-7F3A9C21.pdf'
    sha256      TEXT    NOT NULL CHECK (length(sha256) = 64),
    status      TEXT    NOT NULL CHECK (status IN ('pending', 'signed_screen', 'signed_paper', 'signed_paper_scan')),
    scan_path   TEXT,
    scan_sha256 TEXT,
    created_at  TEXT    NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now')),
    updated_at  TEXT    NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now')),
    CHECK ((issue_id IS NULL) <> (return_id IS NULL)),
    CHECK ((status = 'signed_paper_scan') = (scan_path IS NOT NULL)),
    CHECK ((scan_path IS NULL) = (scan_sha256 IS NULL))
);
CREATE INDEX ix_documents_status ON documents(status);
-- De PDF en zijn hash veranderen nooit (bewijs).
CREATE TRIGGER documents_pdf_immutable BEFORE UPDATE OF file_path, sha256, issue_id, return_id ON documents
BEGIN SELECT RAISE(ABORT, 'documents: PDF is onveranderlijk'); END;

-- ---------- auditlog ----------

CREATE TABLE audit_log (
    id        INTEGER PRIMARY KEY,
    at        TEXT    NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now')),
    user_id   INTEGER,                                    -- bewust geen FK: log blijft na verwijderen gebruiker
    username  TEXT    NOT NULL,                           -- 'system' voor jobs (sync, backup, bewaartermijn)
    action    TEXT    NOT NULL,                           -- '<entiteit>.<werkwoord>', bv. 'issue.create'
    entity    TEXT    NOT NULL,
    entity_id INTEGER,
    details   TEXT    NOT NULL DEFAULT '{}' CHECK (json_valid(details))   -- nooit secrets
);
CREATE INDEX ix_audit_at     ON audit_log(at);
CREATE INDEX ix_audit_entity ON audit_log(entity, entity_id);
CREATE TRIGGER audit_append_only BEFORE UPDATE ON audit_log
BEGIN SELECT RAISE(ABORT, 'audit_log is append-only'); END;
