---
date: 2026-12-10
categories:
  - Releases
---

# Oxplow 0.10 -- Use it from a tablet, and one search

Two big things in 0.10: you can use the Oxplow running on your Mac from a tablet or another computer, and search is one ranked list instead of several. There's also a lot of work on git, speed and not losing things.

**Before you upgrade:** 0.10 starts each project fresh. It doesn't bring over tasks, wiki pages, history or local settings from 0.9. See [Upgrading from 0.9](#upgrading-from-09).

<!-- more -->

## Other devices

- Oxplow ▸ Devices… lets other devices on your network use the Oxplow on this Mac, in a browser. A device shows a code, you type it on the Mac, and it's paired. It's HTTPS only, with a certificate Oxplow makes and each device trusts once.
- The agents, terminals and tasks are shared. Each device has its own stream, thread, tabs, panel layout and recent pages, so a tablet can watch one agent while you edit on the Mac.
- A shared terminal keeps the size of the device typing into it. Another device can take the size over with **Fit to this device**.
- Tablets get their own layout, with the panels in a tray. A long press is a right-click, a terminal has a bar with Esc, Tab, Ctrl and the arrows, and the code editor has selection keys.
- An agent shows pages on the device you used last, or on the one you name.
- `oxplow host serve` runs Oxplow on a server, and the Mac app's launcher connects to it under Other computers. This replaces the old remote daemon setup.

The [other devices guide](../../guide/other-devices.md) has the steps. A phone works too, but it gets the tablet layout for now.

## Search

- One search ranks pages, commands, files, tasks, wiki pages and the rest together: names first, then titles, then contents. Typing `dev` finds `DEV.md`, and no longer every path with a d, an e and a v in it.
- Results come in groups: Pages, Actions, Files, then everything else. Cmd+Enter opens a Search page with every result.

Agents search the same way, through `oxplow_search`.

## Git and files

- Git History reads like a log, with one line per commit and the graph beside it. A file's history is the same page with the file's path in it.
- New Stream starts from a new branch, an existing branch (local or remote) or a worktree you already have.
- Right-click a branch in the branch picker for Pull, Push, Compare, Show History and New Stream from Here.
- Files and folders have a Git ▸ menu with blame, history, diff, compare, rollback and Add to .gitignore. Open In ▸ opens a file in Finder, its default app, a terminal, or on GitHub, GitLab or Bitbucket.
- Discard, worktree removal and smart merge are more careful. They refuse, or leave it to you, when they can't tell that nothing will be lost. Smart merge could combine two edits into code neither side wrote. It now leaves those as conflicts.
- What Oxplow tracks no longer depends on `.gitignore`. Build output is left out, generated files are tracked but don't count in metrics, and everything else is tracked.

## Pages and extensions

- New ways to draw data: time spans in lanes, treemaps and flame graphs, graphs, matrices, and walkthroughs that step through code. Ask an agent to explain how something works and it can build a page from them.
- A page can page through long results, and can grep or parse the project's files.
- Any titled section can be expanded to fill the tab, and you can drag on a line chart to set a date range.
- Every saved agent conversation has a page, including ones you started outside Oxplow.
- An extension can say when to turn itself on. Language packs now turn on when the project has their files. Turn one off and it stays off.

## Everything else

- Opening a project shows its window right away, with a progress bar, instead of nothing until it's ready.
- The app does much less work in the background, and large repos should feel it most. For example, reading a change's analyzer findings took 57 seconds for a 55-file change, and now takes about a tenth of a second.
- Deploying or turning off an extension no longer waits for every collector and command that's running.
- Web links open in your browser. The in-app web window is gone.
- Option+arrow moves by word in the terminal on macOS.

About 550 commits since 0.9, and many of them are small fixes I haven't listed.

## Upgrading from 0.9

0.10 keeps a project's local data in Oxplow's own folder instead of in `.oxplow/` in your checkout, so nothing you commit or check out can change it. I didn't keep a way to move 0.9's data there, so each project starts empty: no tasks, wiki pages, history, snapshots or local settings from before.

- What you commit still works as it did: `.oxplow/project.yaml` and your extensions' sources. Extensions need to be deployed again.
- Your old data isn't deleted. It's still in `.oxplow/`, and Oxplow no longer reads it. Wiki pages are plain markdown in `.oxplow/oxwiki/`, so copy out what you want to keep before you clean up.
- Oxplow adds an `oxplow.projectId` to `project.yaml` the first time it opens a project. Commit it, so everyone's copy has the same id.

If you'd miss your tasks or history, stay on 0.9 for now and tell me. I'd also like to hear how the tablet layout works for you.
