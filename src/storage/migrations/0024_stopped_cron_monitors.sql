-- When someone stopped expecting runs in an Environment, and who: the id of the Member, and the name that they had. All
-- three are NULL from the next Check-in on.
ALTER TABLE cron_environments ADD COLUMN stopped_at INTEGER;
ALTER TABLE cron_environments ADD COLUMN stopped_by INTEGER;
ALTER TABLE cron_environments ADD COLUMN stopped_by_name TEXT;
