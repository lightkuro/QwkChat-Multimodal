# QwkChat

A private chat window for the AI models running on your own PC. It's the companion of [QwkTray](https://github.com/lightkuro/QwkTray-Model-Manager), the tray app that runs the models.

<img src="docs/images/chat-dark.png" width="900" alt="A saved chat in QwkChat, dark theme">

*The pictures show example chats and model names.*

## What it does

- **Saved chats or temporary ones.** Saved chats have a list and folders. A temporary chat is tinted so you can tell, and is never written to disk: when you clear or close it, it's wiped from memory and its models are unloaded.
- **Pick a model for each chat.** QwkTray loads it when you send something, or already while you type if you turn on Load while I type. Pin the models you use most and sort the rest into folders.
- **See how full the context is,** and compact a long chat into a summary to free it up.
- **Agents:** your own instructions, with a model, thinking level and voice of their own if you like.
- **Files to look at and listen to:** attach pictures, recordings and videos, for models that can read them.
- **Web search,** off until you turn it on. It works without setting anything up, or through your own SearXNG in Docker: directly, or over Tor, your VPN or a proxy. You can also use a SearXNG you run elsewhere, or a key from Exa, Tavily or Brave Search.
- **Pictures and speech** from the models you have in QwkTray. Have replies read aloud, or talk with the microphone.
- **On your phone:** use QwkChat from another device over Tailscale or your home network, with chats of its own beside the window on your PC. Off by default.
- **Write ahead:** messages you send while a reply is coming wait in line. Send one now, edit it or cancel it.
- **Theater (experimental, off by default):** two agents play a scene and you direct.
- **Formulas, tables and coloured code** in replies. Running code is off by default.
- **Plugins:** add your own slash commands.
- **Looks:** six themes, each light and dark, your choice of fonts and a chat list that folds away (Ctrl+B).
- **Find a setting:** Ctrl+F in Settings looks through all of them.

### Switch models from the chat

<img src="docs/images/models.png" width="620" alt="The model menu in the chat's header">

### See the context

<img src="docs/images/context.png" width="620" alt="How much of the model's context the chat uses, with a Compact button">

### Keep things in folders

A folder can have a password of its own.

<img src="docs/images/folders.png" width="720" alt="The chat list with open and locked folders">

### Search the web

<img src="docs/images/web-search.png" width="620" alt="A reply that used web search, with its sources">

### Files and folders

Attach pictures, text and code files, or a whole folder. A folder isn't sent along: the model lists, searches and reads what it needs, so it has to be one that can use tools. It can change files too, when the chat's permissions let it. They're in the menu under **Thinking**:

| | Read only | Ask | Auto | Allow all |
|---|---|---|---|---|
| Read files in the folder | yes | yes | yes | yes |
| Run code in a container, offline | no | asks | yes | yes |
| Add or change files (with Undo) | no | asks | yes | yes |
| Delete files (to the Recycle Bin) | no | asks | asks | yes |
| Run code that can go online, or runs on this PC | no | asks | asks | yes |

New chats start with Ask; Settings › Tools › Permissions changes that. Allow all ends when you leave the chat.

### Agents

<img src="docs/images/agent.png" width="620" alt="The agent editor">

### Light theme

The sun or moon at the top switches between light and dark, or it can follow Windows. Settings › Display has the themes and fonts.

<img src="docs/images/chat-light.png" width="900" alt="A saved chat in QwkChat, light theme">

<img src="docs/images/themes.png" width="720" alt="A new chat in the Mint theme">

## What you need

- Windows (it's made on Windows 11), or [Linux](https://github.com/lightkuro/QwkTray-Model-Manager/blob/main/docs/linux.md) with GNOME or another desktop.
- **QwkTray**, with at least one model set up. QwkChat doesn't run models itself. Without QwkTray it opens, and you can read your saved chats, but there's nothing to answer you.
- For the most private web search and for running code in a container: [Docker Desktop](https://www.docker.com/products/docker-desktop/). The rest works without it. Without Docker, web search asks Exa and DuckDuckGo from the app itself.

What a chat can do depends on the model: reading pictures, listening to sound and using tools (web search, for one) each need a model that supports it.

## Set it up

The easy way: [QwkTray's installer](https://github.com/lightkuro/QwkTray-Model-Manager/releases/latest) sets up both. The Linux packages there have both too.

By hand:

1. Set up QwkTray and check that a model runs.
2. Put `QwkChat.exe` in the same folder as `QwkTray.exe`.
3. Start it, or click **Chat** in QwkTray.

`QwkChat.exe --temporary` opens a temporary chat straight away.

To update, click **Settings › Display › Check for updates**. QwkTray looks for a newer release of both apps and asks before installing it.

## Build it

On Linux: [how to build it](https://github.com/lightkuro/QwkTray-Model-Manager/blob/main/docs/linux.md#build-it). On Windows, you need a recent stable [Rust](https://rustup.rs) with the Microsoft C++ build tools.

```powershell
cargo build --release
```

The app is `target\release\QwkChat.exe`.
To share a program you built, use `tools\release.ps1` (PowerShell 7). It keeps your Windows user name and folders out of it. `python tools\third_party_notices.py` updates the [license notices](THIRD-PARTY-NOTICES.txt) that go with it.

The program isn't code-signed, so Windows SmartScreen may warn you about a copy you downloaded.

## Privacy and safety

- **Your chats go to the model on your PC,** not to a cloud service. QwkChat has no account and sends no usage data.
- **Saved chats are plain files unless you turn encryption on.** Until then, any program running as you, and anyone who can copy the files, can read them. Turn it on in Settings › Security, with your Windows login, a passphrase or both. With the Windows login alone, programs running as you can still open them. On Linux it's your desktop login: the key is in your keyring (GNOME Keyring, KWallet). There's no way to recover a forgotten passphrase. If turning encryption off is interrupted, the chats go back to being encrypted.
- **What encryption doesn't cover.** File sizes and dates stay visible, and which folders have agents or voices of their own. An edited file is refused, but putting back an older copy of a file isn't noticed. Changing the password keeps the same key, so an old copy of `vault.json` still opens with the old password.
- **Deleting is best effort.** Files are overwritten before they're deleted, and so are the plain ones when you turn encryption on. SSDs and backups can still hold copies, and so can parts of the disk where a chat was saved earlier.
- **A temporary chat is kept in memory only.** Windows, drivers or a crash report can still hold traces the app can't wipe, and if Windows ends the app by force, its model stays loaded until it's unloaded another way.
- **Web search goes online.** Search engines get the search words, and websites see that a page was opened. The words are chosen by the model, so they can contain things from your chat.
- **Remote access opens QwkChat to your other devices.** It asks for a pairing code. If you turn the code off, anyone who can open the address gets a private chat with your models (never your own chats), which on a home network means anyone on that network. Plain http on a home network can also be read along, so choose the encrypted option there. It uses a certificate made on your PC, which browsers warn about: compare the fingerprint with the one in Settings before you type a code or the password of your saved chats.
- **A device paired with the code, or in your own Tailscale account, counts as yours.** It can do nearly everything the window can: open, rename and delete saved chats, edit agents, and change settings, including running code and plugins. Locked folders ask for their password, which is never taken over plain http. Encryption and its password stay on the PC. For visitors, use guest mode instead of giving out the code. To hide your saved chats from the phone page, turn off Settings › Remote access › Saved chats on phone.
- **Inviting friends online is off until you turn it on** (Settings › Remote access › Guests). It opens a public address through Tailscale Funnel, on a port of its own. Only someone with the invite link gets in, and only to a guest chat: that address has no way to sign in as you, see your chats or change settings. It closes after the time you pick and when QwkChat closes. Friends use your PC's models, and the replies are made on your PC, so send the link only to people you trust.
- **An attached folder is open to the model** until you take it out of the chat. Its tools can't leave the folder, and files that usually hold passwords or keys (`.env`, for one) need your OK each time, whatever the permissions. That goes by their names, so look at what's in a folder before you attach it. The rules are fixed ones: the model isn't asked whether its own requests are safe. What it read can end up in its web searches, so after it looked into a folder each search and page needs your OK, unless you picked Allow all.
- **Undo keeps what a file held before.** That copy is saved with the chat, and encrypted if your chats are.
- **Plugins, and code run on "This PC", can do anything you can.** Both are off by default. Only use what you trust.

QwkChat keeps its chats and settings in `%LOCALAPPDATA%\QwkChat`, on Linux in `~/.local/share/qwkchat`.

## License

Copyright 2026 Lightkuro

[GPL-3.0](LICENSE). The interface is built with [Slint](https://slint.dev). The other software in it is listed in [THIRD-PARTY-NOTICES.txt](THIRD-PARTY-NOTICES.txt), and for Linux in [THIRD-PARTY-NOTICES-LINUX.txt](THIRD-PARTY-NOTICES-LINUX.txt). The [Paper Mono](https://github.com/paper-design/paper-mono) font comes with it, under the [SIL Open Font License](assets/fonts/PaperMono-OFL.txt).

QwkChat is an independent project, not affiliated with or endorsed by Alibaba or the Qwen team.
