# oxwiki.page.write { id?, title?, body }: write a page's file in the oxwiki
# folder of the project's local state (root `local`: on this machine, never in
# a checkout, the same from every worktree), refusing a body whose [[links]]
# don't resolve. The undo puts the file back as it was.

ROOT = "local"
FOLDER = "oxwiki"

def slugify(title):
    out = ""
    for c in title.lower().elems():
        if (c >= "a" and c <= "z") or (c >= "0" and c <= "9"):
            out += c
        elif out != "" and not out.endswith("-"):
            out += "-"
    out = out.rstrip("-")
    return out if valid(out) else None

def valid(slug):
    if slug == "":
        return False
    for part in slug.split("-"):
        if part == "":
            return False
        for c in part.elems():
            if not ((c >= "a" and c <= "z") or (c >= "0" and c <= "9")):
                return False
    return True

# `[[oxwiki:some-page]]` names the same page as `[[some-page]]`.
def page_of(target):
    return target[len("oxwiki:"):] if target.startswith("oxwiki:") else target

def current(slug):
    listed = scope("files.list", {"root": ROOT, "path": FOLDER, "glob": slug + ".md"})["files"]
    if len(listed) == 0:
        return None
    return scope("files.read", {"root": ROOT, "path": FOLDER + "/" + slug + ".md"})["body"]

# When the page was last written (its file's mtime, as its row's `updated_at`
# states it), or None when there is no such page.
def written_at(slug):
    listed = scope("files.list", {"root": ROOT, "path": FOLDER, "glob": slug + ".md"})["files"]
    if len(listed) == 0:
        return None
    return listed[0]["modified_at"]

# Whether the body has a title of its own: a `# ` heading outside code (what
# the collector reads the page's title from).
def has_title(body):
    fenced = False
    for line in body.split("\n"):
        t = line.lstrip()
        if t.startswith("```") or t.startswith("~~~"):
            fenced = not fenced
        elif not fenced and t.startswith("# ") and t[2:].strip() != "":
            return True
    return False

def transform(x):
    i = x["input"]
    body = i["body"]
    slug = i.get("id")
    if slug == None:
        title = i.get("title")
        if title == None:
            return {"refuse": "an oxwiki page needs an `id` (kebab-case) or a `title` to make one from"}
        slug = slugify(title)
        if slug == None:
            return {"refuse": "`" + title + "` makes no page id: give an `id` (kebab-case)"}
        if not has_title(body):
            body = "# " + " ".join(title.split()) + "\n\n" + body.lstrip("\n")
    elif not valid(slug):
        return {"refuse": "`" + slug + "` isn't an oxwiki page id (kebab-case: `some-page`)"}
    before = current(slug)
    # A write that says which version of the page it edited (the edit page
    # does) is refused when the page has moved since: another edit would be lost.
    expected = i.get("expect_updated_at")
    if expected != None and written_at(slug) != expected:
        return {"refuse": "oxwiki page `" + slug + "` changed since you read it (now " + str(written_at(slug)) + "): read it again and redo your edit"}
    # A page the title names is new: one already there is replaced only when
    # the write names it.
    if i.get("id") == None and before != None:
        return {"refuse": "oxwiki already has a page `" + slug + "`: pass `id: " + slug + "` to replace it, or another title"}
    # A page whose file is there but whose row isn't yet (the collector follows
    # the folder a moment after a write) is no dangling link.
    warnings = [
        w for w in scope("links.check", {"body": body, "self": "oxplow:oxplow/knowledge?id=" + slug + "&store=oxwiki"})["warnings"]
        if not (valid(page_of(w["target"])) and current(page_of(w["target"])) != None)
    ]
    if len(warnings) > 0:
        return {"refuse": "a link doesn't resolve: " + "; ".join(["[[" + w["target"] + "]]: " + w["reason"] for w in warnings])}
    path = FOLDER + "/" + slug + ".md"
    return {
        "commands": [{"name": "oxplow.extension_files.write", "input": {"root": ROOT, "path": path, "body": body}}],
        "result": {"id": slug, "page": "oxplow:oxplow/knowledge?id=" + slug + "&store=oxwiki"},
        "inverse": {"commands": [{"name": "oxwiki.page.restore", "input": {"id": slug, "body": before}}]},
    }
