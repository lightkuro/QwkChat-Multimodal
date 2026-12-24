# QwkChat

A private chat window for the AI models running on your own PC. It's the companion of [QwkTray](https://github.com/lightkuro/QwkTray-Model-Manager), the tray app that runs the models.

<img src="docs/images/chat-dark.png" width="900" alt="A saved chat in QwkChat, dark theme">

*The pictures show example chats and model names.*

## What it does

- **Saved chats or temporary ones.** Saved chats have a list and folders. A temporary chat is tinted so you can tell, and is never written to disk: when you clear or close it, it's wiped from memory and its models are unloaded.
- **Pick a model for each chat.** QwkTray loads it when you send something, or already while you type if you turn Autostart on. Pin the models you use most and sort the rest into folders.
- **See how full the context is,** and compact a long chat into a summary to free it up.
- **Agents:** your own instructions, with a model, thinking level and voice of their own if you like.
- **Files to look at and listen to:** attach pictures, recordings and videos, for models that can read them.
- **Web search,** off until you turn it on. Searches go through your own SearXNG, directly or through Tor, your VPN or a proxy.
- **Pictures and speech** from the models you have in QwkTray. Have replies read aloud, or talk with the microphone.
- **On your phone:** open the chat from another device over Tailscale or your home network. Off by default.
- **Formulas, tables and coloured code** in replies. Running code is off by default.
- **Plugins:** add your own slash commands.
- **Looks:** six themes, each light and dark, your choice of fonts and a chat list that folds away (Ctrl+B).

### Switch models from the chat

<img src="docs/images/models.png" width="620" alt="The model menu in the chat's header">

### See the context

<img src="docs/images/context.png" width="620" alt="How much of the model's context the chat uses, with a Compact button">

### Keep things in folders

A folder can have a password of its own.

<img src="docs/images/folders.png" width="720" alt="The chat list with open and locked folders">

### Search the web

<img src="docs/images/web-search.png" width="620" alt="A reply that used web search, with its sources">

### Agents

<img src="docs/images/agent.png" width="620" alt="The agent editor">

### Light theme

The sun or moon at the top switches between light and dark, or it can follow Windows. Settings › Display has the themes and fonts.

<img src="docs/images/chat-light.png" width="900" alt="A saved chat in QwkChat, light theme">

<img src="docs/images/themes.png" width="720" alt="A new chat in the Mint theme">

## What you need

- Windows. It's made on Windows 11.
- **QwkTray**, with at least one model set up. QwkChat doesn't run models itself. Without QwkTray it opens, and you can read your saved chats, but there's nothing to answer you.
- For web search and for running code in a container: [Docker Desktop](https://www.docker.com/products/docker-desktop/). The rest works without it.

What a chat can do depends on the model: reading pictures, listening to sound and using tools (web search, for one) each need a model that supports it.

## Set it up

The easy way: [QwkTray's installer](https://github.com/lightkuro/QwkTray-Model-Manager/releases/latest) sets up both.

By hand:

1. Set up QwkTray and check that a model runs.
2. Put `QwkChat.exe` in the same folder as `QwkTray.exe`.
3. Start it, or click **Chat** in QwkTray.

`QwkChat.exe --temporary` opens a temporary chat straight away.

To update, click **Settings › Display › Check for updates**. QwkTray looks for a newer release of both apps and asks before installing it.

## Build it

You need a recent stable [Rust](https://rustup.rs) with the Microsoft C++ build tools.

```powershell
cargo build --release
```

The app is `target\release\QwkChat.exe`.
To share a program you built, use `tools\release.ps1` (PowerShell 7). It keeps your Windows user name and folders out of it. `python tools\third_party_notices.py` updates the [license notices](THIRD-PARTY-NOTICES.txt) that go with it.

The program isn't code-signed, so Windows SmartScreen may warn you about a copy you downloaded.

## Privacy and safety

- **Your chats go to the model on your PC,** not to a cloud service. QwkChat has no account and sends no usage data.
- **Saved chats are plain files unless you turn encryption on.** Until then, any program running as you, and anyone who can copy the files, can read them. Turn it on in Settings › Security, with your Windows login, a passphrase or both. With the Windows login alone, programs running as you can still open them. There's no way to recover a forgotten passphrase. If turning encryption off is interrupted, the chats go back to being encrypted.
- **What encryption doesn't cover.** File sizes and dates stay visible, and which folders have agents or voices of their own. An edited file is refused, but putting back an older copy of a file isn't noticed. Changing the password keeps the same key, so an old copy of `vault.json` still opens with the old password.
- **Deleting is best effort.** Files are overwritten before they're deleted, and so are the plain ones when you turn encryption on. SSDs and backups can still hold copies, and so can parts of the disk where a chat was saved earlier.
- **A temporary chat is kept in memory only.** Windows, drivers or a crash report can still hold traces the app can't wipe, and if Windows ends the app by force, its model stays loaded until it's unloaded another way.
- **Web search goes online.** Search engines get the search words, and websites see that a page was opened. The words are chosen by the model, so they can contain things from your chat.
- **Remote access shows the open chat to other devices.** It asks for a pairing code. If you turn the code off, anyone who can open the address can read and use that chat, which on a home network means anyone on that network. Plain http on a home network can also be read along, so choose the encrypted option there. It uses a certificate made on your PC, which browsers warn about: compare the fingerprint with the one in Settings before you type a code or the password of your saved chats.
- **A device paired with the code (or in your own Tailscale account) counts as yours.** It can also change common settings and unencrypted agents, and list your saved chats if you turn that on on the PC. Locked folders, encrypted agents, protection, remote access, running code and plugins stay on the PC. For visitors, use guest mode instead of giving out the code.
- **Plugins, and code run on "This PC", can do anything you can.** Both are off by default. Only use what you trust.

QwkChat keeps its chats and settings in `%LOCALAPPDATA%\QwkChat`.

## License

Copyright 2026 Lightkuro

[GPL-3.0](LICENSE). The interface is built with [Slint](https://slint.dev). The other software in it is listed in [THIRD-PARTY-NOTICES.txt](THIRD-PARTY-NOTICES.txt). The [Paper Mono](https://github.com/paper-design/paper-mono) font comes with it, under the [SIL Open Font License](assets/fonts/PaperMono-OFL.txt).

QwkChat is an independent project, not affiliated with or endorsed by Alibaba or the Qwen team.
