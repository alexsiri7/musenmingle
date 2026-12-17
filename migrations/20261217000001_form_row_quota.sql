-- Site-wide daily cap on rows the public forms store (issue #509): the
-- per-client rate limits key an IPv6 client by its /64, so a client holding
-- a /48 has ~65k buckets. One row per form (`form`, the table it stores
-- into) and London date (`day`); `stored` counts the rows taken that day
-- (`repo::reserve_form_row`, in the submission's transaction, so a
-- rolled-back submission gives its slot back). Submissions over the cap
-- (`suggestions::STORED_PER_DAY`, `contact::STORED_PER_DAY`) are answered
-- 429 and not stored.
--
-- Migrations are APPEND-ONLY: never edit this file once merged.

CREATE TABLE events.form_row_quota (
    form   TEXT    NOT NULL CHECK (form IN ('site_suggestions', 'contact_requests')),
    day    DATE    NOT NULL,
    stored INTEGER NOT NULL CHECK (stored >= 0),
    PRIMARY KEY (form, day)
);
