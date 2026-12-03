-- Remember selected ACP agent options (model, thinking level, mode) per
-- conversation so restarting the server or reopening/resuming the session
-- restores the user's choices instead of resetting to the agent's default.
ALTER TABLE conversations ADD COLUMN acp_config_json TEXT;
