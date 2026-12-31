-- Records that a connection's re-login notice was sent, so a notice that failed to send is
-- retried by the next job pass and a sent one is never sent twice.
ALTER TABLE connections ADD COLUMN notified_reauth INTEGER NOT NULL DEFAULT 0;
