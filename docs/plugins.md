# Writing a plugin for QwkChat

A plugin is a program of yours in a folder of its own. It can add slash commands, offer tools to models, and bring recordings into the voice library. It isn't part of QwkChat, so updates leave it alone.

1. Open **Settings › Extensions › Plugins › Add a plugin › Open folder**, and make a folder there with your program and a `plugin.json`.
2. Click **Reload** and turn it on. QwkChat shows what it runs and what it gets first.

A plugin runs as you: it can read your files and use the network. QwkChat turns it off when any file in its folder changes, until you turn it on again, so keep logs and settings somewhere else. In temporary chats it's off unless you allow it.

## plugin.json

| Key | What |
|---|---|
| `name`, `description`, `version` | Shown in the settings |
| `run` | The program and its arguments, for commands and links: a file in the folder, or a name such as `python` |
| `commands` | A list of `name`, `args` and `help`: slash commands |
| `reads_chat` | `true`: commands get the chat so far too |
| `mcp` | The program to run as an MCP server, for tools |
| `agent` | `name` and `instructions` of an agent made for those tools. The settings then offer to make it |
| `starters` | Buttons that begin a chat with the tools: `where` (`workflows`, where a workflow is added), `title`, `text` and `prompt` |
| `recordings` | For the voice library: `files` (more kinds to choose from, such as `mp4`), and `link`, `button` and `tip` for a box that takes a link |
| `timeout` | Seconds one request may take: 60 if left out, 900 at most |

`QWKTRAY_DIR` in its environment is the folder QwkTray is in.

## Commands
The program is started for each command. It reads one JSON object, writes one, and ends.
```json
{"qwkchat": 1, "command": "wc", "input": "the text after it", "private": false}
```
With `reads_chat` there's also `chat`, a list of `role` and `content`. Answer with any of these:
```json
{"text": "markdown to show", "images": [{"data": "<base64>"}], "prompt": "text for the message box", "error": "what went wrong"}
```

## Links to recordings
It gets the link and an empty folder, puts the sound there and names the file. QwkChat deletes the folder afterwards.
```json
{"qwkchat": 1, "recording": "https://…", "folder": "C:\\…"}
```
```json
{"sound": "clip.m4a", "name": "Its title"}
```

## Tools for models
`mcp` runs an [MCP](https://modelcontextprotocol.io) server over its input and output, for as long as the window is open. Any that runs on this PC will do, for example:
```json
{"name": "Files", "mcp": ["npx", "-y", "@modelcontextprotocol/server-filesystem", "C:\\Notes"]}
```
Both the 2026-07-28 version and older ones work. QwkChat uses its tools, its `instructions`, and resources that are web addresses, which become buttons.

- Nobody gets the tools until you choose an agent or every chat under **Who may**. Guests and subagents never do.
- A tool with `readOnlyHint` just runs. For any other, the user is asked before each call.
- Better: ask yourself, once you know what would change. Answer the call with `input_required` and an `elicitation/create` without fields, and set `"_meta": {"qwkchat/asks": true}` on the tool. The first line of the message is the title, a ``` block in it is shown as code, and the rest goes below. Forms with fields aren't supported.
- A resource can have `"_meta": {"qwkchat/where": ["pictures"], "qwkchat/shared": "http://…"}`: the pages its button is on besides the settings (`pictures`, `workflows`), and its address for the user's other devices.
