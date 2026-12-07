-- Whether a deployment ever ran. A deployment recorded but held (it never
-- went live) is not one a rollback goes back to. Rows from before this
-- column were all live at some time as far as anyone can tell.
ALTER TABLE extension_deployment ADD COLUMN activated INTEGER NOT NULL DEFAULT 1;
