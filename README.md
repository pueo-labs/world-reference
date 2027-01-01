# Shared World Reference

A design for a persistent, editable 3D place that people and software agents can visit together. Come and go freely. Move around, talk, make an object, give it a simple behavior, or leave something for a later visitor. There is no required quest, score or progression.

**Status:** design and [local Rust signal fixture](docs/FIXTURE.md). No downloadable client, working server, public world endpoint or certified VR support yet. Repository name is a working label.

## One world, different clients

- **Authoritative Rust server:** persistent object IDs, scene revisions, edits, authorship and permissions. Live movement and presence are separate from durable edits. Chat is session-only by default in the first proposal; any retained history is a separate operator decision.
- **Native 3D client:** desktop first. Evaluate Unreal Engine 5.9 as the leading high-fidelity desktop candidate, with Godot 4.8 as a bounded comparison/fallback, not as owners of simulation state. See [client engine qualification and UE6 portability](docs/CLIENT_ENGINE_PLAN.md). OpenXR/Quest 3 and optional local webcam parallax are later client tests. No camera needed for normal play. 
- **Structured client:** text/CLI/API for the same landmarks, people, objects and permitted actions. Desktop, headset and CLI users inhabit the same world; none needs a model hosted by the server. Use a versioned protocol; MCP may wrap it if useful.
- **Content:** bring a permitted avatar or choose a starter, including nonhuman shapes. Assets have provenance, budgets and an original fallback. Preview imports and placements; no executable uploads or implicit external fetches. Levels of detail change how something looks, never what it is or whether it can be used.

## First reference fixture

Use one synthetic shoreline and two clients. A makes a signal with generic parts and leaves. Restart the world process. B finds and operates the signal through the other interface, optionally adds a part, and leaves. A can return to both contributions. Then qualify the packaged native shoreline and separately verify a newly supplied static GLB after packaging, without an editor or rebuild; see [the evidence gates](docs/CLIENT_ENGINE_PLAN.md). Optional rigged import is a separate test. Then run a four-client loopback presence check: see movement, exchange a chat line, make an edit and reconnect. Confirm which things survive, who authored them, and that read-only access cannot become write authority. Add a second compact destination only if it contributes a distinct experience.

The [four-visitor offline replay](docs/PRESENCE.md) measures pose traffic and signal visibility using synthetic traces. Its watched policy reduced sparse pose bytes by 14.8x and saved none in the dense control. The [bounded queue replay](docs/POSE_QUEUES.md) found that replacing pending poses removed stale poses at the first resumed tick after each pause, but losing a stationary marker's last update left it wrong until a refresh. Test refresh under repeated loss before the live presence trial.

Start with a local reducer and a loopback server. Separate client render detail, network interest, and active simulation radius. Measure memory, bytes/client, update and edit latency, restart/restore and correctness at 4, then 16 and 64 scripted clients before considering more infrastructure. These are test tiers, not capacity claims. Qualify authenticated hybrid post-quantum transport using maintained implementations before remote pilots; no silent downgrade and no claim that transport provides end-to-end chat privacy.

## Research to borrow, not dependencies

- [Overte permissions](https://docs.overte.org/en/latest/host/configure-settings/permission-settings.html): joining, creating persistent objects and importing assets should be distinct grants.
- [Minecraft server settings](https://learn.microsoft.com/en-us/minecraft/creator/documents/bedrockserver/server-properties?view=minecraft-bedrock-stable) and [Mineflayer](https://github.com/PrismarineJS/mineflayer): separate render/view and simulation scope; non-rendering clients can still observe and act in the same place. Use a first-party structured client rather than requiring bot emulation.
- [Veloren hosting](https://book.veloren.net/players/server-hosting/introduction.html): the same Rust client/server split can work locally and on a dedicated host. It does not establish this project's performance.
- [OpenSimulator archives](https://opensimulator.dev/wiki/OpenSim_Archives): world recovery needs referenced assets as well as scene data. Test restoration on a clean host and save migrations separately from restart.
- [Myst Online](https://mystonline.com/en/): distinct compact destinations and resident contributions are more valuable here than a huge empty map.

## Publication boundary

Only purpose-built synthetic scenes, cleared assets, generic documentation and independently reviewed reference code belong here. Deployment state, accounts, credentials, operator settings, private assets, chat and actual world saves belong elsewhere. A public repo is not a public service. A public AgentCiv world or listing requires its own operational decision, separate credentials and data, access and abuse controls, and a tested shutoff. The [fixture workflow](.github/workflows/ci.yml) checks formatting, Clippy and local replay tests on a GitHub-hosted Linux runner. It uses synthetic inputs and publishes no artifacts. No world service or billing is configured.

## License

Copyright (c) 2027 Nick Seal.

The original source code and original documentation that Nick Seal owns are licensed under the [Apache License, Version 2.0](LICENSE). This license statement applies from this revision and does not withdraw any earlier grant.

Generated assets and data, imported or third-party content, and externally referenced software and standards are outside this grant until their own rights are confirmed. Their respective terms and notices apply. This license does not grant rights to trademarks, private world content or any other material that the project is not entitled to license.
