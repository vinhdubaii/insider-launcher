-- ISL is not the Modrinth app. It does not send usage statistics to Modrinth
-- unless the user turns them on in Settings.
UPDATE settings SET telemetry = FALSE, personalized_ads = FALSE WHERE id = 0;
