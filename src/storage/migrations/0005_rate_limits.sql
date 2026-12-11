-- The most Events a minute. Without one there is no limit.
ALTER TABLE projects ADD COLUMN rate_limit INTEGER;
