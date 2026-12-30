# Shared Galaxies — Requirements

What Shared Galaxies needs to achieve, in plain terms. Designs, specs, and implementations are checked against these outcomes. Examples here are examples, not closed lists.

## 1. Purpose

Players across independent Star Wars Galaxies servers (SWG Restoration, SWG Source, SWGEmu Core3, and future variants) can discover communities, share identity and stories, and play together in Shared Spaces — without changing what makes each home galaxy distinct or risking any home galaxy's saved data.

## 2. Player Experience & Transitions

- **No client relaunch:** Players can travel between their home galaxy and Shared Spaces, and directly from one Shared Space to another, without relaunching their game client. Support multiple entry and exit methods, including character selection and uninterrupted in-world travel, while preserving character UI continuity.
- **Arbitrary Scenes:** A Space can be any Scene — interiors, outdoor worlds, or space environments — not a fixed set of rooms or activity templates.
- **Home social services stay alive:** Tells, guild chat, chat rooms, and mail keep working during a visit unless an Origin galaxy chooses otherwise.
- **Honest compatibility:** A Space is a Scene plus zero or more capability or Script Module requirements. Galaxies and clients declare their support; players can see exactly what they lack and whether admission is permitted for their role.
- **Capability-aware presentation:** Present content according to each client's actual capabilities. Support new content wherever possible — including through streaming, supplemental CRCs, or installed assets — transform representations where appropriate, and disclose unmet requirements rather than silently substituting broken or missing required assets.

## 3. Home Data Safety

- **Zero persistent Home impact:** Prevent Space gameplay from causing persistent changes to Home characters, possessions, or economies at the source.
- **No wealth transfers:** Items and credits never transfer between galaxies.
- **Optional read-only notices:** A Space may send optional factual notifications back to an Origin galaxy, carrying no value and no instructions to mutate Home state.
- **Preserve ordinary Home services:** Enforce isolation without breaking unrelated non-persistent Home services such as chat and mail.

## 4. Flexible Gameplay & Cross-Galaxy Translation

Applies to *any* gameplay or content a Space wants — not just combat.

- **Space authority & full expressiveness:** A Shared Space owns the visit world, receives client inputs, and sends corresponding client outputs. Anything an Origin server's gameplay or combat can do should be expressible in a Shared Space — reproducing, combining, modifying, or replacing Origin mechanics, or building completely custom experiences from scratch — subject to honest per-Origin capability availability and disclosure.
- **Complete visit state:** Expose the complete applicable visitor object graph and native state needed for supported mechanics — including nested objects, items, attributes, buffs, timers, and stateful behavior — while preserving engine-specific differences and keeping all visit mutations isolated to the visit.
- **Origin Catalogs:** Catalogs let creators reference real Origin definitions and metadata reliably and detect incompatible upstream changes early, instead of relying on brittle hardcoded strings.
- **General, reusable Transformers:** Reusable, composable Transformers can translate any supported data, behavior, or presentation across Origins, Spaces, and clients — with explicit mappings where needed — so individual Space scripts stay focused on the experience itself.

## 5. Practical for Server Owners

- **Minimal Home changes & repeatable onboarding:** Integrating and maintaining an Origin Galaxy should require minimal changes to its existing systems, with repeatable onboarding that helps owners identify compatibility changes.
- **Real functionality without rewrites or forced disclosure:** Origins can offer their real gameplay functionality and underlying data while retaining control over what they disclose. Routine upstream changes should carry through without maintaining a separate rewrite of their game logic.
- **Multi-engine support:** Support SWG Restoration, SWG Source, SWGEmu Core3, and future variants while accommodating their different architectures.

## 6. Social & Community Network

- **Standalone Platform Accounts:** A Platform Account belongs to the player and to no galaxy. Players sign in with a method they already have, such as Discord, Google, a passkey, a link sent by email, or an Origin Galaxy that offers its website for it. They can attach several and remove any of them while another one still works. There are no Platform passwords, keys or paper codes to look after. A Platform outage never locks anyone out of their game, and a galaxy that closes never locks anyone out of their Passport if they attached another method.
- **No account needed to play:** Entering a Shared Space from the game never requires a Platform Account.
- **Linking characters:** Players prove that a character is theirs by entering a short code from the Platform in the game, on that character. This works for every Origin Galaxy without a website or login server. A galaxy can also offer linking on its own website through OAuth. Both ways lead to the same character, so a galaxy can start with one and add the other without breaking a link or losing history.
- **Passport:** Players choose which characters and history appear on their Passport. Linked characters, alternates included, remain private until their player shows them.
- **Unlinking and reconnecting:** Unlinking hides a character and its verified history and deletes neither. The same Platform Account gets both back by linking again. Whoever else proves that the character is theirs now takes it over, with the records its galaxy signed and nothing that the earlier player wrote or chose.
- **Independent communities:** Players can create, discover, and join communities across galaxies through guilds, federated interests, Discord listings, events, and Holonet news — with no central top-level forum, chat, or home game server.
- **Space creation & self-hosting:** Creators can assemble and provision playable Spaces from the website using Scenes and compatible modules. Shared Core is open and self-hostable. Initial demonstrations built from these general tools include cantina games, player duels, and space combat (not fixed platform categories).
- **Founding & forking:** Communities can quickly establish and onboard new galaxies, including forks where the original owner permits them.
- **Independent control & local moderation:** Space moderation remains local. Origins retain control over participation, and platform listings are independently managed.

## 7. Working Rules

- **Don't invent restrictions:** Treat examples as examples, not closed lists. Do not add artificial blocks (such as disabling chat/mail or banning Origin scripts) as side effects of an implementation choice.
- **Be honest about what's running:** Never claim real Origin mechanics are running if they are disabled or approximated, and do not silently fabricate unsupported behavior.
- **Prove risky assumptions early:** Prove the riskiest assumptions early against representative real systems (including cross-server mechanics, modification, isolation, and real clients). Stop and report when a direction appears infeasible, disproportionately costly, difficult to maintain, or dependent on accumulating workarounds.
