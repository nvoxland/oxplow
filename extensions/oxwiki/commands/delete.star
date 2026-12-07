# oxwiki.page.delete { id }: delete a page's file; the undo writes it back.

# The pages are in the project's local state on this machine (root `local`).
ROOT = "local"
FOLDER = "oxwiki"

def transform(x):
    slug = x["input"]["id"]
    path = FOLDER + "/" + slug + ".md"
    listed = scope("files.list", {"root": ROOT, "path": FOLDER, "glob": slug + ".md"})["files"]
    if len(listed) == 0:
        return {"refuse": "oxwiki has no page `" + slug + "`"}
    before = scope("files.read", {"root": ROOT, "path": path})["body"]
    return {
        "commands": [{"name": "oxplow.extension_files.delete", "input": {"root": ROOT, "path": path}}],
        "result": {"id": slug, "deleted": True},
        "inverse": {"commands": [{"name": "oxwiki.page.restore", "input": {"id": slug, "body": before}}]},
    }
