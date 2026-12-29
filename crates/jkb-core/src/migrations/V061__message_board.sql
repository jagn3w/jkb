-- The agent message board, and the three deliberation roles that post to it (the "Investigator,
-- advocate and judge roles for agent deliberations" design, `jkb_core::message_board`).
--
-- Numbered the next one after the landing branch's highest: refinery refuses a database whose
-- history is past a version it has not applied (`MissingVersion`, refinery-core 0.10.1
-- `verify_migrations`, `abort_missing` on by default), so migrations must be contiguous in landing
-- order.
--
-- **The board.** Posts grouped by topic, a topic made of channels. A task topic is named by its
-- task's canonical uid, and every topic has a `main` channel; a sub-channel is one point under
-- discussion, argued in rounds. Topics and channels are created by their first post: there is no
-- create op, so there is no empty-topic litter.
--
-- APPEND-ONLY, NOT CHANGELOGGED and NEVER REAPED, following `reviews` and `task_transitions`: a case
-- was argued and a judgement was given, and `jkb undo` does not un-happen them. No cascade from
-- `items`: a task topic outlives `item rm`, and an `undo` of the rm finds it again (`items` is
-- AUTOINCREMENT, V010, so a kept row can never attach to a new item that reused the id).
--
-- The board is kept apart from the message queue (`mq_*`, V017) on purpose. mq reaps, its
-- `producer` is a request field any hook holder sets, and its consumer groups answer "what have I
-- not processed yet"; a deliberation needs a permanent log whose authors cannot be forged. The board
-- only PRODUCES on mq: a best-effort `board.posted` wake-up on the `board` topic, so a waiter learns
-- of a post without polling the board.

CREATE TABLE board_topics (
    id              INTEGER PRIMARY KEY AUTOINCREMENT,
    -- A task topic is its task's canonical uid. Other kinds are other prefixes, by a later
    -- migration that widens `kind`.
    name            TEXT NOT NULL UNIQUE CHECK (length(name) > 0),
    kind            TEXT NOT NULL CHECK (kind IN ('task')),
    -- The task, for kind = 'task'. Deliberately no foreign key: the topic outlives `item rm`, and
    -- an enforced reference would refuse the removal instead.
    subject_item_id INTEGER,
    created_at      TEXT NOT NULL,
    CHECK (kind <> 'task' OR subject_item_id IS NOT NULL)
);
CREATE INDEX idx_board_topics_subject ON board_topics (subject_item_id);

CREATE TABLE board_channels (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    topic_id   INTEGER NOT NULL REFERENCES board_topics (id),
    name       TEXT NOT NULL CHECK (length(name) BETWEEN 1 AND 48),
    -- The options the channel's creating post declared: a JSON array of 2 to 8 labels, or NULL.
    options    TEXT,
    max_rounds INTEGER NOT NULL DEFAULT 3 CHECK (max_rounds BETWEEN 1 AND 10),
    created_at TEXT NOT NULL,
    UNIQUE (topic_id, name)
);

CREATE TABLE board_posts (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    channel_id   INTEGER NOT NULL REFERENCES board_channels (id),
    kind         TEXT NOT NULL CHECK (kind IN
                     ('post', 'finding', 'case', 'question', 'rebuttal', 'judgement')),
    -- Derived, never chosen: 1 plus the questions before it in its channel. NULL in `main`.
    round        INTEGER CHECK (round IS NULL OR round >= 1),
    option       TEXT CHECK (option IS NULL OR length(option) BETWEEN 1 AND 64),
    stance       TEXT CHECK (stance IS NULL OR stance IN ('rebuttal', 'answer', 'concession')),
    -- A question's addressee; NULL asks every option.
    addressed_to TEXT,
    body         TEXT NOT NULL CHECK (length(body) BETWEEN 1 AND 65536),
    -- The author, from the caller's principal alone: no request field names any of these.
    author_role  TEXT NOT NULL CHECK (length(author_role) > 0),
    author_label TEXT NOT NULL CHECK (length(author_label) > 0),
    grant_id     INTEGER,
    session      TEXT,
    agent_id     TEXT,
    agent_type   TEXT,
    txn_id       INTEGER NOT NULL,
    created_at   TEXT NOT NULL,
    CHECK (kind NOT IN ('case', 'rebuttal') OR option IS NOT NULL),
    CHECK ((kind = 'rebuttal') = (stance IS NOT NULL)),
    CHECK (kind = 'question' OR addressed_to IS NULL)
);
CREATE INDEX idx_board_posts_channel ON board_posts (channel_id, id);

-- What a judgement cites: every case and rebuttal of its channel, written in its transaction.
CREATE TABLE board_post_reads (
    judgement_id INTEGER NOT NULL REFERENCES board_posts (id),
    cited_id     INTEGER NOT NULL REFERENCES board_posts (id),
    PRIMARY KEY (judgement_id, cited_id)
);

-- A binding gains the channel, and an advocate's option, beside its task. First bind wins for each,
-- as for the task.
ALTER TABLE agent_bindings ADD COLUMN channel TEXT;
ALTER TABLE agent_bindings ADD COLUMN option TEXT;
CREATE INDEX idx_agent_bindings_point ON agent_bindings (item_id, channel);

-- The three new roles, in the three tables whose `role` CHECK lists every role (V022, V025).
-- SQLite cannot alter a CHECK, so each is rebuilt with the create-new / copy / DROP / rename V027
-- used, ids preserved. The harness (`migrate::run`) holds `PRAGMA foreign_keys = OFF` around it and
-- runs `foreign_key_check` afterwards; `role_grants.parent_id` references its own table, and the
-- copy keeps every id, so every reference stays valid.

CREATE TABLE role_grants_new (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    token_hash  TEXT NOT NULL UNIQUE,
    role        TEXT NOT NULL CHECK (role IN
                    ('operator', 'coordinator', 'designer', 'implementer', 'reviewer',
                     'systemic_reviewer', 'investigator', 'advocate', 'judge')),
    agent       TEXT NOT NULL CHECK (length(agent) > 0),
    item_id     INTEGER,
    parent_id   INTEGER REFERENCES role_grants (id),
    granted_at  TEXT NOT NULL,
    txn_id      INTEGER,
    revoked_at  TEXT,
    container   INTEGER NOT NULL DEFAULT 0 CHECK (container IN (0, 1))
);
INSERT INTO role_grants_new
    (id, token_hash, role, agent, item_id, parent_id, granted_at, txn_id, revoked_at, container)
SELECT id, token_hash, role, agent, item_id, parent_id, granted_at, txn_id, revoked_at, container
  FROM role_grants;
-- The high-water mark, kept: a grant is never deleted, but a sequence is never allowed to fall.
CREATE TEMP TABLE v061_seq AS
    SELECT COALESCE((SELECT seq FROM sqlite_sequence WHERE name = 'role_grants'), 0) AS seq;
DROP TABLE role_grants;
ALTER TABLE role_grants_new RENAME TO role_grants;
CREATE INDEX idx_role_grants_item ON role_grants (item_id);
CREATE INDEX idx_role_grants_parent ON role_grants (parent_id);
DELETE FROM sqlite_sequence WHERE name = 'role_grants';
INSERT INTO sqlite_sequence (name, seq)
SELECT 'role_grants', MAX(high_water) FROM (
    SELECT COALESCE(MAX(id), 0) AS high_water FROM role_grants
    UNION ALL
    SELECT seq FROM v061_seq
);
DROP TABLE v061_seq;

CREATE TABLE agent_role_map_new (
    agent_type  TEXT PRIMARY KEY,
    role        TEXT NOT NULL CHECK (role IN
                    ('operator', 'coordinator', 'designer', 'implementer', 'reviewer',
                     'systemic_reviewer', 'investigator', 'advocate', 'judge'))
);
INSERT INTO agent_role_map_new (agent_type, role) SELECT agent_type, role FROM agent_role_map;
DROP TABLE agent_role_map;
ALTER TABLE agent_role_map_new RENAME TO agent_role_map;

CREATE TABLE workflow_agents_new (
    name        TEXT NOT NULL,
    version     INTEGER NOT NULL,
    workflow    TEXT NOT NULL,
    role        TEXT NOT NULL CHECK (role IN
                    ('operator', 'coordinator', 'designer', 'implementer', 'reviewer',
                     'systemic_reviewer', 'investigator', 'advocate', 'judge')),
    fragment    INTEGER NOT NULL DEFAULT 0 CHECK (fragment IN (0, 1)),
    describe    TEXT NOT NULL,
    template    TEXT NOT NULL,
    permissions TEXT NOT NULL,
    hands_off_to TEXT NOT NULL,
    based_on    TEXT,
    defined_at  TEXT NOT NULL,
    PRIMARY KEY (name, version)
);
INSERT INTO workflow_agents_new
    (name, version, workflow, role, fragment, describe, template, permissions, hands_off_to,
     based_on, defined_at)
SELECT name, version, workflow, role, fragment, describe, template, permissions, hands_off_to,
       based_on, defined_at
  FROM workflow_agents;
DROP TABLE workflow_agents;
ALTER TABLE workflow_agents_new RENAME TO workflow_agents;
