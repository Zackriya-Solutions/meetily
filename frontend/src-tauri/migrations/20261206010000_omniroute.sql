-- Migration: a second route to Claude through OmniRoute (an Anthropic-compatible
-- gateway): its own key and its own model name. The direct Anthropic key stays in
-- anthropicApiKey and is tried first.

ALTER TABLE settings ADD COLUMN omniRouteApiKey TEXT;
ALTER TABLE settings ADD COLUMN omniRouteModel TEXT;
