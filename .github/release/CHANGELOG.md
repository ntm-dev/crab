# Changelog

All notable user-facing changes to Crab are listed here, newest first.

## Unreleased

- **Agent Workflows**, opened from the activity bar: draw a diagram of tasks, choose the agent that does each one, connect them, and run them. Tasks that do not depend on each other run at the same time, each in its own git worktree.
- A Coordinator node can add tasks while the workflow runs. An Integrator node runs last and gathers what the other nodes left.
- A workflow can run by itself, once, every day or from Monday to Friday: click **Schedule** in its toolbar. It runs while Crab is open with the folder it was scheduled from; a run that is more than an hour late is skipped. Each node can also wait: set **Start** in its sidebar to a number of minutes or a time of day, and its card shows a clock. An arrow can wait too: select it and type how many minutes pass between the end of one node and the start of the next. The list of workflows marks those with a timer with a clock, yellow while a run has nodes left waiting for theirs, and counts the nodes that ran and those that wait.
- The results of a run show an overview, the time each task took, its failures and the files it changed. Each node shows its result, the prompt it was sent and its earlier tries.
- Workflows can be imported from TOML, and earlier runs can be opened again from the run history.
- Each node of a run has an **Activity** tab: every tool its agent used with its time, input and output, the MCP calls on their own, the files it created or edited, its artifacts and its subagents. Crab records this itself, so it does not depend on what the agent keeps. Chats from before this version lack the output of Claude Code's tools and the times.
- A workflow whose agent runs out of usage or loses its connection is paused, not failed, and says why. It goes on in the same chats by itself when the limit resets or the service is back, also after Crab was closed, or when you click **Continue**. Turn off **Continue Paused Workflows** in the Agent Chat settings (`resume_paused_workflows`) to always decide yourself.
- Turn on **Show Sessions Outside Crab** in the **…** menu of the chat list, by a right click beside the chats, or in the Agent Chat settings (`show_outside_sessions`) to see the Claude Code sessions that run in a terminal or in the background, and the OpenCode 2 sessions that are at work, under a heading of their own in the chat list. Click one to read along. Send it a message to continue it in Crab: Crab first tells you what the session is doing and asks before it ends it there.
- Watch a chat live: right-click it in the list and choose **Watch Live**, or click **Watch live** under its message box. A tab draws the chat's agent and each subagent it starts as nodes, while they work; click one to see what it does.
- The subagents at work in a chat are listed over its message box with what each is doing; click one to read along beside the chat. A Claude Code session outside Crab shows its subagents too, and **Watch live** works for it.
- The marks at the left edge of a chat stand in the middle of the whole chat and, when there is room, say when each message was sent.
- Your messages in a chat have a color of their own and the same text size as the replies, and the notes over the message box are joined to it.
- How much of the context and of your plan is used is shown as a bar in five parts. It turns yellow from 75% and red from 90%.
- A chat, a workflow and a **Watch Live** tab can be moved to a window of their own: right-click the tab and choose **Move into New Window**. A chat takes along what you were writing. Close the window to bring its tabs back.
- The row under a chat's message box says in which folder, worktree and branch the chat works.
- Click the context bar of a Claude Code chat to see what fills its context: messages, tools, skills, memory files and the rest, each with its tokens, and lists of the MCP tools, skills and memory files. The size at which chats are compacted can be chosen there too.
- Files dropped on the message box of a chat are added to the message. Dropped anywhere else on a chat in the editor area, they open as usual.
- Chats always open in a tab of the editor area, also after you moved one to the side panel. One that is open in the side panel stays there.
- Right-click a session that runs outside Crab in the chat list to open it in a tab or in the side panel, watch it live, fork it or copy its ID. A chat that shows such a session can be moved to the side panel, and says how much of its context is used when it is one of Claude Code. While such a session works, it has the same spinner as your other chats.
- Turn on **Show Cloud Sessions** in the **…** menu of the chat list, or in the Agent Chat settings (`show_cloud_sessions`), to see the Claude Code sessions of your account that have a page on claude.ai: those that run in the cloud and those with Remote Control on. Click one to open it on the web, or right-click it to open it in a terminal or archive it.
- The chat list has a filter: show only the chats that work, need your input or are archived, those of one agent, or those of all projects.
- Right-click a chat to stop its agent, end its session or archive the chat. A session outside Crab can be ended there too; Crab asks first.
- **Open in Terminal** in a chat's menu goes on with a Claude Code chat in Claude Code's own app, in Crab's terminal. When you exit it there, what was said is added to the chat in Crab. **Show Terminal** goes to the terminal of Crab a session outside its chats runs in. **Open in Web** opens the page of a session that has one.
- Type `/btw` and a question in a Claude Code chat to ask something on the side, also while the agent works or in a session outside Crab. The answer shows over the message box and does not become a part of the chat.
- `/remote-control` in a Claude Code chat lets you go on with it on claude.ai and in the Claude app, signed in to the same account, while Crab is open. What is written and answered there shows in Crab too. It stays on until you turn it off, end the session or close Crab.
- `/plan` has Claude Code plan first and work once you approve the plan; write what to plan after it, or type it alone to turn planning on and off.
- `/rewind` takes a Claude Code chat back to before one of your messages, with the files Claude edited since or without. It knows the messages sent from this version on.
- `/memory` lists the files Claude Code reads at the start of every chat and opens the one you choose.
- `/permissions`, `/context`, `/usage`, `/tasks`, `/copy`, `/rename` and `/branch` work in a Claude Code chat with Crab's own controls. A command that needs Claude Code's own app offers to open the chat in a terminal.
- A session with Remote Control on has a mark in the chat list.
- The details of a Claude Code subagent say which model it works with, by name and version, in a live chat, in a workflow and in the chat itself. In a live chat each subagent has the same mark as in a workflow.
- The answer of a Claude Code subagent is shown as text when you open the subagent, not inside a tool call.
- The model picker lists the newest Claude models first, by their names, and each one once. Its reasoning slider is half as high.
- The chat list has a new icon in the activity bar. Pointing at an icon there always shows the name of its panel, also while the panel is open.
- The steps, MCP calls and subagents listed for a workflow node or a live chat show how they went by the color of their icon, without a mark in front. The node picked has a tinted background instead of a second border around it.
- The button beside **Watch live** under a chat's message box opens the details of the chat beside it: the steps its agent took with their input and output, the MCP calls, the files and artifacts, and its subagents. Drag its edge to resize it.
- The details in a live view can be resized by dragging their edge, as in a workflow.
- The subagents of OpenCode say which model they work with.
- The live view of a chat has **Fit view**, **Follow live** and a mini map, as a workflow has, and its details no longer run under the scrollbar.
- The chat list uses the text sizes and colors of the Git and Search panels, and shows as much of a chat's title as there is room for. Titles were cut after 20 characters before; those of your older chats are restored.
- The spinner of a working chat, the Crab keymap button in the welcome page and the badge show the Crab logo instead of the one of another app.
- Fixed the download of the speech model, which failed because its files had moved. If it fails for another reason, the message now says why.
- The subagents a node's agent starts are drawn beside the node while the workflow runs and after, as small cards with a badge that find free room by themselves; your own nodes stay where you put them. Click one to see what it did. Those of Claude Code say how many tokens of context they hold. **Subagents** in the toolbar hides or shows them. A Claude Code node whose agent left subagents working in the background is done only once they are, so the nodes after it start from the complete result and its cost counts them.
- The chat of a workflow node that is done says that changes from there on do not go into the workflow. Once the workflow has ended, a button there uses the new result and runs the nodes after it again.
- Turn on **Clean Up Agent Sessions of Workflow Nodes** in the Agent Chat settings (`clean_up_agent_sessions`) to delete the copy Claude Code and OpenCode keep of the chats of finished nodes after 7 days, or with the workflow. Off by default; Crab's own copy stays.
- When a workflow ends, the git worktrees of its finished tasks are removed after their work is saved. Turn off `clean_up_workflow_worktrees` in the `agent_chat` settings to keep them.
- When you step in the debugger, the highlight goes straight to the new line instead of first returning to the previous one, and Crab asks for the new position without waiting for the window to redraw.
- Debug adapters no longer stay behind when Crab quits, crashes or is killed. One that did kept its port, so the next debug session could not start.
- Watch expressions are kept for each project, across debug sessions and restarts of Crab. They also show in the Debug panel while no session runs, and one that cannot be evaluated says why.
- Breakpoints are no longer lost when their file is missing while Crab starts, for example because another branch is checked out; they return as soon as the file does. They are also no longer lost when Crab is closed before it has finished opening the project. Opening a folder together with a file in it (`crab folder folder/file`) no longer discards the breakpoints and the layout saved for the folder.
- The file finder finds the file of a PHP class by its full name, such as `Modules\Beauty\Models\Store`.
- The Search panel shows a progress bar under its title while it searches, and the number of results and files below the search fields.
- Language servers, and the processes they start, no longer stay behind and use memory when Crab quits, crashes or is killed.
- The status bar changes color while a debug session is running, and the line the debugger stopped at has the yellow of VS Code. Themes can set `status_bar.debugging.background` and `status_bar.debugging.foreground`.
- Back and Forward in the title bar return to the tabs of chats, workflows and **Watch Live**, and work while a side panel has the focus.
- Colors that language servers provide are on by default, on top of the usual syntax colors. Set `semantic_tokens` to `off` to go back.
- The Panda themes and the dark and light VS Code Modern and VS Code 2026 themes color more kinds of code, closer to the VS Code themes they come from.

## 1.0.9 - 2026-12-28

- Settings has an **Update Channel** option. Choose **Beta** to receive pre-releases with features that are still being tested; Crab checks for them right away. Choose **Stable** (or run the `auto update: return to stable` command) to go back: Crab installs the latest stable release even when it is older than the beta you are running.
- Fixed the scrollbar of the Stashes and Worktrees lists in the Git panel: after you scrolled the list, the thumb jumped to the top and could not be dragged. It now stays where the scroll position puts it.
- The terminal tooltip shows the full working directory of the terminal right above the shell integration line, and not only with Show Details. The text in the tooltip can be selected and copied. Tabs and the header still show the folder name.
- When a beta newer than your stable version is out, Crab tells you once, with a button that switches to the Beta channel and another that shows what the beta has that stable has not.
- Bookmarks have their own panel, opened from the activity bar: each one is listed with its file, line and label. Right-click a bookmark to rename it or give it a color. The Go menu has Toggle Bookmark and Bookmarks.
- Right-click the empty space of the activity bar to choose which entries it shows.
- The active tab of the editor and of the bottom panel has rounded corners that flow into the content below it, and hovering another tab rounds it the same way.
- Drag the corner where the sidebar meets the bottom panel to resize both at once.
- Fixed split terminals, and the panel's hidden tabs, not coming back after a restart.

## 1.0.8 - 2026-12-17

- Clicking a line on the old side of a split diff, such as a deleted line, shows the commit that introduced it, like the blame of an editor. It works in the file diff, in the project, branch, staged and unstaged diffs, and in the commit, stash and file history diffs.
- In the file diff view, Cmd+F opens a search bar above the side that has the cursor. The old and the new text each have their own search bar, query and matches, like in VS Code.
- In the file diff view, Stage, Unstage, Restore, Stage All, Unstage All and Commit are icon buttons with tooltips, and the Stage, Unstage and Restore buttons on each changed hunk are icons too.
- The Git commit list loads 50 commits at a time, loads more as you scroll, and returns to the top after a pull, a branch switch or reopening the section.
- Picking a branch that another worktree has checked out opens that worktree instead of failing.
- Clicking a worktree in the Git panel asks where to open it (this window or a new one) in a modal at the top of the window, instead of a menu over the rows.
- Selected text in popups that render Markdown (commit details, the blame card, hover cards) stays readable with themes whose selection color is opaque; the highlight is now drawn under the text instead of over it.
- The Settings window opens on the screen of the window you are working in, not on the main screen.
- A `.json` file that contains comments is opened as JSONC, so the comments are no longer reported as errors. A file that you mapped to JSON in `file_types` stays JSON.
- The Stashes and Worktrees lists in the Git panel get a scrollbar when they overflow, in a column of its own so it does not lie over the rows.
- Hover buttons in the Git panel (Changes, Stashes, Worktrees, Commits) take no room until you hover the row, so names are not cut short, and each button gets its own hover background.
- With a single terminal, Split and Kill are buttons in the terminal panel header and the "…" menu is not shown (it would be empty). Terminal tabs, the header and the terminal tooltip show the name of the folder the terminal runs in.
- Tooltips close when you click and stay closed until the pointer leaves, and they are placed below (or above) the element instead of on the mouse, so they do not cover what you hover. The blame card and the hover card above the code close on click, and the blame card sits above the line.
- New terminals ask which folder to start in when several folders are open. The rows of that modal, and of the "Open in…" modal for worktrees, no longer stick out of the modal when hovered, and long folder paths are cut short.
- Untracked files up to 50 MiB show their line counts.
- Untitled files keep their `Untitled-N` names after a restart.
- Collapsed sections in the debugger stay collapsed across sessions.
- A long match count in the find bar no longer covers the close button.
- Language server messages, formatting failures and environment errors show in the Output tab.
- A toast stays on screen while the pointer is on it, and a dragged scrollbar thumb keeps its hover color.
- Native context menus show multi-key shortcuts, with new shortcuts for Copy Path, Copy Relative Path and Reveal in Finder.

## 1.0.7 - 2026-12-07

- Explorer has "Open With..." and the editor tab menu has "Reopen Editor With..." to pick Text Editor or a preview (Markdown, SVG, tabular data) from a quick pick.
- Worktrees in the title bar picker and the Git panel show open-in-this-window and open-in-new-window buttons on hover. Clicking a worktree in the Git panel asks where to open it.
- Files opened from a commit appear as italic preview tabs that the next single click replaces; double click keeps the tab. Open-changes actions reuse one tab instead of opening many.
- Word-level diff highlights match VS Code: new lines fill edge to edge and multi-line changes fill to the right edge.
- Clicking a gutter change bar no longer scrolls to the cursor.
- The terminal tab title follows the running program (for example `docker`).
- Debug "Terminate All Threads" works, and stopping a debug session no longer hangs on an unresponsive adapter.
- A maximized terminal is restored when a file opens in the editor.
- Staging a file no longer asks about merge conflicts once all conflict markers are gone.
- Lines in SVG and other diff views no longer wrap when soft wrap is off.

## 1.0.6 - 2026-12-04

- Search, Source Control and Chat panel titles match Explorer, and sub-section headers share one style. Explorer hides the root entry when a single folder is open.
- Sections in Explorer and Source Control can be resized by dragging the sashes and reordered by dragging the headers.
- Zoom (UI and editor font size), Explorer section order and heights, and Git section sizes are remembered between sessions. Icons scale with zoom, the commit editor zooms, and a toast appears at the zoom limit.
- The loading icon is the same size as the download icon.

## 1.0.5 - 2026-12-03

- Hovering a commit in Git History shows GitLens-style buttons on the row (Undo, Push, Open All Changes, Copy SHA, Open on Remote). The commit popup shows branch, tag and remote refs with distinct icons and keeps its message on one line up to 66% of the window width.
- Popover pickers (project, branch, worktree) look like native macOS menus: translucent background, blurred backdrop and a soft shadow. Themes can set `menu.background`, `menu.border` and `menu.shadow`.
- Auxiliary windows have a compact mode, and the command center box in the title bar is centered.

## 1.0.4 - 2026-11-30

- Source Control shows a conflict and merge tree with a yellow "Merging X into Y" row, commit avatars, and an expandable "Compare Working Tree with base" row with ahead, behind and files-changed counts.
- The Changes menu gains Publish and remote options. Hovered and keyboard-focused rows use the same color.
- The download progress ring in the title bar is round and matches the size of the other update status icons.
- Opening a folder that is already open in another Crab window asks before switching to that window.

## 1.0.3 - 2026-11-26

- Git panel, Source Control, diff views and Search follow the VS Code layout.
- Debug panel sections are ordered Variables, Watch, Frames, Breakpoints. They can be collapsed, resized and dragged to reorder or merge.
- Debug panel gains a Watch section. The top strip keeps its buttons pinned to the right when the side bar is resized.
- Debug Console and Adapter Logs moved to the bottom panel's Debug Console tab, with Console and Adapter Logs buttons to switch between them.

## 1.0.2 - 2026-11-18

- A notification appears when a new version is available or ready to install, with a Restart button.
- Files with a warning are yellow (`rgb(204, 167, 0)`) and modified files without a warning are `rgb(226, 192, 141)`, in the Explorer and in editor tabs.
- Title bar and status bar text use the general font size. The title bar can be dragged to move the window, and the project name button shows a chevron.
- Placeholder and input text in the editor, search bar, keymap editor and extensions page use the general font size.
- The zoom icon in the status bar is larger and centered in its button.
- Terminal list tooltip uses VS Code colors and a smaller arrow centered on the divider.
- Git change marks in the editor gutter no longer spill outside the rounded editor corners.
- "Check for Updates" is in the Help menu on Windows and Linux (the Crab menu on macOS) and works even when auto-update is off. It now reports when you are up to date.
- The `ZED_UPDATE_EXPLANATION` environment variable is now `CRAB_UPDATE_EXPLANATION`.

## 1.0.1 - 2026-11-17

- New app icon, and a README logo that stays visible on light backgrounds.
- Title bar gains Customize Layout, Toggle Primary Side Bar and Toggle Panel buttons, with a layout menu like VS Code's.
- Search, selection controls and editor controls moved next to the split button in the editor tab bar, with the same icon style as the Explorer.
- Indentation menu follows VS Code: detects indentation when a file opens, picks the tab size from a list, converts the whole file between spaces and tabs, and no longer writes to your settings file.
- Notification bell is white and shows a dot for unread notifications. Notifications show their source and have a copy button and VS Code-style buttons.
- Status bar shows a `{}` icon before the language, has more room between items, and shows its items right after a restored split layout opens.
- Terminal list can be resized by dragging its edge. Right-click a terminal to rename it or change its icon or color.
- Terminal tab title follows the title set by agent CLIs such as Claude Code, Codex, Copilot and Gemini.
- Terminal command marks are drawn as sharp icons and no longer get stuck on the wrong line when a program clears the scrollback.

## 1.0.0 - 2026-11-16

- New Agent Chat panel in the activity bar. Chat with Claude Code, Codex or OpenCode using the CLIs you already have installed and signed in; no API keys needed.
- Agent chats support slash commands, `@` file mentions and `$` skills, with a menu that completes them as you type. Files, commands and skills picked from the menus show up as badges.
- Attach images by pasting, dropping or using the paperclip button, and download images from chats.
- The chat sidebar has pins, custom sections, an archive, search and grouping by project. Chats can be renamed, forked and restored on restart, and open in a side panel with multiple tabs.
- Subagents and background commands can be observed from the bar under the chat box. Search inside a chat with the Find bar.
- Choose permission modes and effort from the model picker. Claude models use their largest context window by default.
- Sound and desktop notifications when an agent finishes, needs you or hits an error. Notifications are off by default.
- Voice dictation in the chat box, using a local speech model that downloads on first use.
- Enable Agent Chat setting hides the agent panel and everything agent-related. Individual agents can be hidden from the new chat menu.
- Write commit messages with agents from the Git panel.
- Add "VS Code Dark Modern" and "VS Code Light Modern" themes, now the default, with VS Code's terminal colors. Default fonts and sizes match VS Code. Crab Light and Crab Dark themes are also included.
- Symbols is the default icon theme. Inter at 350 weight is the interface font.
- Problems tab opens as a table in the bottom panel, with filters, severity filters and a tree view.
- Terminal panel lists terminals in a side list, with command status dots (zsh), a Ports tab, and tabs that follow the title set by the running program.
- Right-click the panel tab row to show or hide tabs, move the panel, hide it, or switch between icons and labels.
- Status bar shows the git branch, indentation, and "Ln 1, Col 1", with a menu to convert indentation.
- Project panel gains an "Open Editors" section, New File, New Folder, Refresh and Collapse All buttons, git status letters and error counts, and a Get Info item. Copied files can be pasted into other windows and apps. Delete always moves to the Trash.
- Easy switching between multiple open projects in a window, with a dot while an agent is working or needs you.
- Search has its own panel with VS Code-style input boxes and a Toggle Search Details button.
- Git panel: multi-select, "Pull From" to pull any branch from any remote, expandable commits in History, and the `git.graph_date_format` setting.
- New `project_panel.open_mode`, `activity_bar.position` and `activity_bar.icon_size` settings.
- Add Vietnamese (Tiếng Việt) as an interface language. Choose it in settings or set `"ui_language": "vi"`.
- Support for Intel Macs, and smaller downloads on macOS, Linux and Windows.
- Bracket pair colorization is on by default, and Quick open and the command palette open near the top of the window.
- Syntax highlighting for XML and SVG files.
- Panda Crab theme with the Panda Syntax terminal colors is now the default, together with VSCode Icons and VS Code key bindings.
- Notification center follows VS Code: toasts stack up to three at a time and disappear after a few seconds while staying in the center, duplicates are merged, long messages collapse, and the bell offers Clear All and Do Not Disturb. Notifications show their source and have a copy button.
- Status bar gains a zoom indicator, a bell for notifications, and a "Select Indentation" menu to change, detect and convert indentation.
- Zoom now scales the interface as well as the editor.
- Explorer shows the Outline section, folder colors that reflect the git status of their contents, and VS Code-style header buttons.
- Many fixes to agent chat, the Windows installer, scrolling and theme colors.
