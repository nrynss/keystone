// Evidence log and distinct-day counts read answers by time.
CREATE INDEX answer_answered_at IF NOT EXISTS FOR (a:Answer) ON (a.answered_at)
