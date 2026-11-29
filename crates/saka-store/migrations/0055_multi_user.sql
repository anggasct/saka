CREATE TABLE user (
  id            TEXT    PRIMARY KEY,
  handle        TEXT    NOT NULL UNIQUE CHECK (length(handle) BETWEEN 2 AND 40),
  display_name  TEXT    NOT NULL CHECK (length(display_name) BETWEEN 1 AND 80),
  instance_role TEXT    NOT NULL CHECK (instance_role IN ('owner','member')),
  disabled_at   INTEGER,
  created_at    INTEGER NOT NULL,
  updated_at    INTEGER NOT NULL
) STRICT;

INSERT INTO user (id, handle, display_name, instance_role, disabled_at, created_at, updated_at)
VALUES (
  '00000000-0000-4000-8000-5a4b00000001',
  'owner',
  'Owner',
  'owner',
  NULL,
  COALESCE(
    (SELECT MIN(created_at) FROM credential),
    (SELECT MIN(created_at) FROM device),
    (SELECT MIN(applied_at) FROM schema_migration),
    0
  ),
  COALESCE(
    (SELECT MIN(created_at) FROM credential),
    (SELECT MIN(created_at) FROM device),
    (SELECT MIN(applied_at) FROM schema_migration),
    0
  )
);

CREATE TABLE project_member (
  project_id TEXT    NOT NULL REFERENCES project(id),
  user_id    TEXT    NOT NULL REFERENCES user(id),
  role       TEXT    NOT NULL CHECK (role IN ('architect','developer','viewer')),
  added_by   TEXT    NOT NULL,
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL,
  PRIMARY KEY (project_id, user_id)
) STRICT;
CREATE INDEX project_member_user_idx ON project_member (user_id, project_id);

CREATE TABLE credential_v55 (
  id           TEXT    PRIMARY KEY,
  user_id      TEXT    NOT NULL REFERENCES user(id),
  name         TEXT    NOT NULL CHECK (length(name) BETWEEN 1 AND 100),
  passkey      TEXT    NOT NULL CHECK (json_valid(passkey)),
  created_at   INTEGER NOT NULL,
  last_used_at INTEGER,
  revoked_at   INTEGER
) STRICT;

INSERT INTO credential_v55 (id, user_id, name, passkey, created_at, last_used_at, revoked_at)
SELECT id, '00000000-0000-4000-8000-5a4b00000001', name, passkey, created_at, last_used_at, revoked_at
FROM credential;

DROP TABLE credential;
ALTER TABLE credential_v55 RENAME TO credential;
CREATE INDEX credential_user_idx ON credential (user_id) WHERE revoked_at IS NULL;

CREATE TABLE device_v55 (
  id           TEXT    PRIMARY KEY,
  user_id      TEXT    NOT NULL REFERENCES user(id),
  name         TEXT    NOT NULL CHECK (length(name) BETWEEN 1 AND 100),
  kind         TEXT    NOT NULL CHECK (kind IN ('local_cli','client')),
  token_sha256 TEXT    NOT NULL UNIQUE,
  created_at   INTEGER NOT NULL,
  last_used_at INTEGER,
  revoked_at   INTEGER
) STRICT;

INSERT INTO device_v55 (id, user_id, name, kind, token_sha256, created_at, last_used_at, revoked_at)
SELECT id, '00000000-0000-4000-8000-5a4b00000001', name, kind, token_sha256, created_at, last_used_at, revoked_at
FROM device;

DROP TABLE device;
ALTER TABLE device_v55 RENAME TO device;
CREATE UNIQUE INDEX device_one_local_cli ON device(kind) WHERE kind = 'local_cli';
CREATE INDEX device_user_idx ON device (user_id) WHERE revoked_at IS NULL;

CREATE TABLE pairing_code_v55 (
  id             TEXT    PRIMARY KEY,
  purpose        TEXT    NOT NULL CHECK (purpose IN ('setup','passkey','token','invite')),
  code_sha256    TEXT    NOT NULL UNIQUE,
  failed         INTEGER NOT NULL DEFAULT 0 CHECK (failed >= 0),
  target_user_id TEXT    REFERENCES user(id),
  invite_payload TEXT    CHECK (invite_payload IS NULL OR json_valid(invite_payload)),
  created_by     TEXT    NOT NULL,
  created_at     INTEGER NOT NULL,
  expires_at     INTEGER NOT NULL,
  used_at        INTEGER,
  CHECK ((purpose = 'invite') = (invite_payload IS NOT NULL))
) STRICT;

INSERT INTO pairing_code_v55 (
  id, purpose, code_sha256, failed, target_user_id, invite_payload,
  created_by, created_at, expires_at, used_at
)
SELECT
  id, purpose, code_sha256, failed, '00000000-0000-4000-8000-5a4b00000001', NULL,
  created_by, created_at, expires_at, used_at
FROM pairing_code;

DROP TABLE pairing_code;
ALTER TABLE pairing_code_v55 RENAME TO pairing_code;
CREATE INDEX pairing_code_live ON pairing_code(purpose, expires_at) WHERE used_at IS NULL;
CREATE INDEX pairing_code_target_user_idx ON pairing_code(target_user_id) WHERE target_user_id IS NOT NULL AND used_at IS NULL;

ALTER TABLE inbox_item ADD COLUMN assignee_user_id TEXT REFERENCES user(id);
CREATE INDEX inbox_item_assignee_idx ON inbox_item (assignee_user_id, state) WHERE assignee_user_id IS NOT NULL;

ALTER TABLE work_item ADD COLUMN triggered_by_user_id TEXT REFERENCES user(id);

DELETE FROM user_link
WHERE owner NOT LIKE 'user:%'
  AND (
    EXISTS (
      SELECT 1 FROM user_link u2
      WHERE u2.integration_id = user_link.integration_id
        AND u2.owner = 'user:00000000-0000-4000-8000-5a4b00000001'
    )
    OR id NOT IN (
      SELECT id FROM (
        SELECT id, ROW_NUMBER() OVER (PARTITION BY integration_id ORDER BY updated_at DESC, id DESC) AS rn
        FROM user_link
        WHERE owner NOT LIKE 'user:%'
      ) WHERE rn = 1
    )
  );

UPDATE user_link
SET owner = 'user:00000000-0000-4000-8000-5a4b00000001'
WHERE owner NOT LIKE 'user:%';

UPDATE user_link_authorization
SET state = 'expired', device_nonce = NULL, device_ciphertext = NULL
WHERE owner NOT LIKE 'user:%'
  AND state = 'pending'
  AND (
    EXISTS (
      SELECT 1 FROM user_link_authorization a2
      WHERE a2.integration_id = user_link_authorization.integration_id
        AND a2.owner = 'user:00000000-0000-4000-8000-5a4b00000001'
        AND a2.state = 'pending'
    )
    OR id NOT IN (
      SELECT id FROM (
        SELECT id, ROW_NUMBER() OVER (PARTITION BY integration_id ORDER BY updated_at DESC, id DESC) AS rn
        FROM user_link_authorization
        WHERE owner NOT LIKE 'user:%' AND state = 'pending'
      ) WHERE rn = 1
    )
  );

UPDATE user_link_authorization
SET owner = 'user:00000000-0000-4000-8000-5a4b00000001'
WHERE owner NOT LIKE 'user:%';
