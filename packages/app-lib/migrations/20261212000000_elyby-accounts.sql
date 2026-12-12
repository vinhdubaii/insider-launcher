-- Which service a Minecraft account signs in with: 'microsoft' or 'elyby'.
-- For Ely.by accounts, refresh_token holds the clientToken of the session.
ALTER TABLE minecraft_users
ADD COLUMN account_type TEXT NOT NULL DEFAULT 'microsoft';
