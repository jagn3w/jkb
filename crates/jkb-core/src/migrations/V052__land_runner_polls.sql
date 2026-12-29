-- When each container's land runner last checked in. `exec::land::due` (the runner's poll, every
-- 10 s) upserts its host's row with the boot that polled and when, and `exec::land::request` refuses a
-- landing while no runner has polled within `exec::land::RUNNER_LIVE_MS` and no landing is running:
-- a stopped container, a crash-looping runner or an image older than the runner would otherwise queue
-- a landing nothing takes, and it would wait a day unclaimed.
--
-- One row per host: the latest boot of it that polled. Operational liveness, not content — like
-- `exec_delivery` (V035) and `mq_groups.last_poll_at` it is not changelogged, and `jkb undo` has
-- nothing to restore here.

CREATE TABLE land_runner_polls (
    host    TEXT PRIMARY KEY CHECK (length(host) > 0),
    boot    TEXT NOT NULL CHECK (length(boot) > 0),
    seen_at INTEGER NOT NULL
);
