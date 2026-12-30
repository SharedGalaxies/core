---
status: accepted
---

# Standalone Platform Accounts, character linking, private alts, and space-scoped moderation

Each Origin Galaxy remains the login authority for its own game, and a Platform Account is an identity of its own that no galaxy controls. Players sign in to the Platform with any method they attached, and link characters by proving in the game, or on a galaxy's website, that the characters are theirs. Links between Character Shells are private by default. Moderation in a Shared Space is strictly scoped to that space (plus an Origin Galaxy kill-switch) and never triggers automatic bans on an Origin Galaxy.

## Signing in

- **Any method, from any direction.** A Sign-in Method is a row in one table: which kind of provider, which provider, and the provider's own ID for the person. Discord, Google, passkeys, links sent by email and Origin Galaxies all use it, and so does whatever comes later. A new provider needs configuration and perhaps code, but no new schema.
- **Nothing to look after.** The Platform issues no passwords, sign-in keys or recovery codes. A second method is what helps a player who loses the first.
- **Methods are never merged by guessing.** Two methods belong to one account only because its player, signed in, attached both. Equal email addresses prove nothing.
- **An account keeps one method that works.** Removing the last one is refused. A method counts only while it can be used, so a closed galaxy does not. Deleting the account is a separate choice.
- **An attached method is not up for grabs.** Attaching one that belongs to another account is refused, without saying whose it is.
- **Signing in with a galaxy is the player's choice.** Whoever runs that galaxy could sign in as them, which the page says. Linking a character never turns this on. A player who starts this way is asked to attach another method, so that the account outlives the galaxy.
- **Playing needs none of this.** An Origin Galaxy gets visit tokens with its adapter token and the character's ID.

## Linking characters

A character is known by `(origin_galaxy_id, canonical_character_id)` however it was linked.

- **In the game, for every galaxy.** The player gets a Link Code on the Platform and enters it on the character they want to link. The Origin Galaxy sends the code with that character's ID, authenticated with the adapter token it already uses for visits. A code works once, for ten minutes, and is stored as a hash.
- **On the galaxy's website, where there is one.** The galaxy offers OAuth 2.0 with PKCE and lets the player tick characters. It can serve as a Sign-in Method as well.
- **Changing tiers breaks nothing.** A galaxy can start with codes and a thin handoff, add an Origin Runner and Catalog, and add a website later. Since the key stays the same, so do links and history.

## Unlinking, reconnecting and changing hands

At any time a character has at most one Platform Account, linked or unlinked.

| What happens | Result |
| --- | --- |
| The player unlinks a character or a whole galaxy | It leaves every public view with its verified history and its place in guild rosters. Records, memberships and the choice to show it are kept. Visits under way go on. |
| The same account links it again, either way | Its records, memberships and visibility are as they were. Its name, title, look and guild are what the galaxy says now. Interests that only players of that galaxy can have went with its last linked character, and the player picks them again. |
| Another account proves that it is theirs, either way | It moves in one step. The new player gets the character, hidden, with the records its galaxy signed about it, under new addresses. The earlier account loses the character and its memberships through it, and keeps everything else. |
| Two accounts prove it at nearly the same time | The later proof counts, in whatever order the answers arrive. The Platform numbers proofs as it takes a code or asks a galaxy. That decides who has a character. Whether it is linked is that player's own latest choice: what they started before they unlinked something of the galaxy links nothing, and neither does a proof from before their game account left the character out on the galaxy's website. What such an answer proved waits among their unlinked characters. |
| The account that has it is deleted | It is free for whoever proves it next. For an hour, and until somebody next signs in after that, the Platform keeps the character's ID and the number of its last proof, and nothing about the player, so that an older proof still on its way does not count. |
| The galaxy closes | Its characters stay as they are and can be unlinked. They cannot be linked again. |

What a player wrote belongs to their account and never moves: the profile, history in their own words, and the choice of what to show. Each account can see when its own characters were linked, unlinked or taken over, but not by whom.

## Considered Options

- **Platform as mandatory SSO IdP + shared network bans (rejected):** Creates a single point of failure where a Platform outage locks players out of every linked galaxy, and lets one server's staff decision ban players across independent servers.
- **A sign-in key with paper recovery codes (rejected):** Needs no provider, but gives players a secret to store and a second one for when they lose it.
- **Linking through OAuth only (rejected):** Leaves out every galaxy without a website or login server.
- **Deleting what is unlinked (rejected):** A change of mind, or a galaxy that is away for a while, would cost players history that cannot be signed again.
- **Standalone accounts + linking by code or OAuth + opt-in public links + space-scoped moderation (chosen):** Keeps every Origin Galaxy operationally independent, protects player alt privacy, and gives Shared Space owners, Platform hosts, and Origin Galaxies clear, non-overlapping safety controls.

## Consequences

- If the Platform goes offline, every Origin Galaxy continues running normally.
- If a galaxy or another provider goes away, players who attached a second method still get in.
- An Origin Galaxy that can sign visitors in with its adapter token can also link characters. It needs a place in the game to enter a code.
- An Origin Galaxy is trusted about its own characters and no others. It learns nothing about the Platform Account behind a code.
- Records about a character are visible to whoever holds it, so a galaxy signs only what may go with the character.
- Shared Space owners/moderators can mute, kick, or ban visitors from their space (returning them home immediately via Shared Core), and Origin Galaxies can block spaces or disconnect their Origin Adapter at any time.
- The MVP stub auth seam in Layer B models opaque per-galaxy visitor tokens rather than assuming a central game-login database.
