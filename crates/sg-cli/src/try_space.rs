//! Tries a Shared Space out with visitors who do what a list of actions says.
//!
//! Each line is one action, such as `use ana Rod rack`. What comes of it is written out as the visitors
//! would notice it, with the time on the clock of the trial.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::io::Write;
use std::time::Duration;

use anyhow::{bail, ensure, Context, Result};
use sg_collision::{Outside, Vec3};
use sg_gateway::trial::{Seen, Trial};
use sg_modules::{AssetPackId, GalaxySupport, RequirementId, SpaceRequirements, SYS_SPATIAL_V1};
use sg_proto::{
    AssetPackClaim, CharacterShell, ClientSupport, CommandIntent, DisplayFrame, EmoteAction,
    GalaxyEvent, HookFrame, LeaveSpace, ModuleFrame, MoveIntent, MoveRejection, OriginCall,
    OriginReply, OriginRule, OriginTrigger, Payload, PostureChange, SceneEntityUsed, SceneFrame,
    SpatialChat, SuiButton, SuiKind, SuiOpen, SuiResponse, Transform, VisitRole,
};
use sg_script::Limits;
use sg_space::scene::Scene;
use sg_space::{posture_from_name, posture_name};

use crate::check::Runnable;

/// What the actions are, for whoever asks.
pub const ACTIONS: &str = "\
Each line is one action. Names of visitors are single words; the rest of a line can be a text.

  enter NAME [from GALAXY] [without ID ...]  NAME arrives. Their galaxy supports all that the Space
                                             uses, except for the IDs
  leave NAME                                 NAME goes home
  walk NAME to OBJECT                        By its name or its id in the scene, straight ahead
  walk NAME to X Z [in CELL]                 CELL is `building/cell`, a cell's name or its number
  use NAME OBJECT                            Chooses the use of an object from its radial menu
  say NAME TEXT
  emote NAME EMOTE
  posture NAME POSTURE                       standing, crouched, prone, sitting or lying_down
  pick NAME ROW                              Chooses a row of the open window: its number or its text
  ok NAME [TEXT]                             Presses OK in the open window, after typing TEXT
  cancel NAME                                Closes the open window
  command NAME COMMAND [#TAG ...] [at OTHER] [{JSON}]   A command that NAME's galaxy asks about
  trigger NAME TRIGGER [{JSON}]              A trigger that NAME's galaxy asks about
  event NAME EVENT [{JSON}]                  Something that NAME's galaxy tells the Space
  reply NAME {JSON}                          Answers the oldest call or table lookup of the Space
  fail NAME TEXT                             The same, with an error
  wait SECONDS                               Time goes by at once, 30 days at most
  look NAME                                  Where NAME is, and what they can use
  expect TEXT                                Fails unless TEXT is part of what the last action brought
  ! ACTION                                   Fails unless the action does
  # a remark";

/// Where somebody comes from if nothing is said about it.
const SOME_GALAXY: &str = "example";
/// How long a step on the way somewhere takes.
const STEP: Duration = Duration::from_millis(500);
/// How close to an object somebody goes who walks to it, in metres.
const CLOSE: f32 = 1.5;
/// Most steps that somebody takes on one walk. At the usual speed, no way through a scene takes as many.
const MAX_STEPS: usize = 10_000;

struct Visitor {
    galaxy: String,
    visit_id: u64,
    /// The open windows, the last one on top.
    windows: Vec<SuiOpen>,
    /// The ids of calls and table lookups that the galaxy was asked and has not answered. The
    /// scripts may have stopped waiting for some.
    calls: VecDeque<u64>,
    /// What the galaxy applies by itself.
    rules: Vec<OriginRule>,
    last_move: u64,
    /// Whether they are shown the objects of the scene.
    sees_things: bool,
    is_gone: bool,
}

/// Something in the scene, as visitors see it.
struct Thing {
    name: String,
    use_label: String,
    place: Transform,
}

/// A Shared Space that is being tried out.
pub struct Session<W> {
    trial: Trial,
    out: W,
    requirements: SpaceRequirements,
    /// The version of each asset pack whose contents are known, by its fingerprint.
    versions: BTreeMap<AssetPackId, String>,
    visitors: BTreeMap<String, Visitor>,
    /// The objects of the scene, for those who are shown them.
    things: BTreeMap<u64, Thing>,
    scene_ids: Vec<(u64, String)>,
    /// What the last action brought.
    lines: Vec<String>,
    /// Something went wrong in the scripts.
    pub scripts_failed: bool,
    /// The first error that the last action was answered with.
    refused: Option<String>,
    last_hook: u64,
}

impl<W: Write> Session<W> {
    /// Opens the Space. `seed` decides on the random numbers of its scripts.
    pub fn begin(run: Runnable, seed: i32, out: W) -> Result<Self> {
        let Runnable {
            config,
            policy,
            program,
            contents,
            profiles,
        } = run;
        let versions = contents.iter().map(|(pack, contents)| {
            let version = contents.hashes.first().or(contents.template_hashes.first());
            (pack.clone(), version.cloned())
        });
        let versions = versions.filter_map(|(pack, version)| Some((pack, version?)));
        let versions = versions.collect();
        let requirements = config.requirements.clone();
        ensure!(
            !matches!(config.scene.collision.outside, Outside::Space(_)),
            "visitors fly through this Space, and a trial has no ships. Try it with a node"
        );
        let trial = Trial::begin_with_profiles(
            config,
            contents,
            profiles,
            policy,
            program,
            Limits::default(),
            seed,
        )?;
        let mut session = Self {
            scene_ids: trial.scene_ids(),
            trial,
            out,
            requirements,
            versions,
            visitors: BTreeMap::new(),
            things: BTreeMap::new(),
            lines: Vec::new(),
            scripts_failed: false,
            refused: None,
            last_hook: 0,
        };
        session.show()?;
        Ok(session)
    }

    /// Carries out every action of a list, up to the first one that fails.
    pub fn run(&mut self, actions: &str) -> Result<()> {
        for (number, line) in (1..).zip(actions.lines()) {
            self.act(line)
                .with_context(|| format!("line {number}, `{}`", line.trim()))?;
        }
        Ok(())
    }

    /// Carries out one action.
    pub fn act(&mut self, line: &str) -> Result<()> {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            return Ok(());
        }
        if let Some(action) = line.strip_prefix('!') {
            return match self.act(action) {
                Ok(()) => bail!("it should have failed, and did not"),
                Err(error) => self.line(&format!("(as it should: {error:#})")),
            };
        }
        let (verb, rest) = first_word(line);
        if verb == "expect" {
            ensure!(!rest.is_empty(), "say what to expect");
            let found = self.lines.iter().any(|line| line.contains(rest));
            let brought = self.lines.join("\n  ");
            ensure!(found, "nothing of the sort happened, only:\n  {brought}");
            return Ok(());
        }
        self.lines.clear();
        self.refused = None;
        writeln!(self.out, "> {line}")?;
        self.carry_out(verb, rest)?;
        self.show()?;
        self.refused.take().map_or(Ok(()), |error| bail!(error))
    }

    fn carry_out(&mut self, verb: &str, rest: &str) -> Result<()> {
        if verb == "wait" {
            let seconds: f64 = rest.parse().context("`wait` takes a number of seconds")?;
            let time = Duration::try_from_secs_f64(seconds)
                .context("`wait` takes a number of seconds from 0 on")?;
            return Ok(self.trial.wait(time)?);
        }
        let (name, rest) = first_word(rest);
        ensure!(!name.is_empty(), "say who: `{verb} NAME ...`");
        match verb {
            "enter" => return self.enter(name, rest),
            "look" => return self.look(name),
            "walk" => {
                let goal = rest.strip_prefix("to ").context("`walk NAME to ...`")?;
                return self.walk(name, goal.trim());
            }
            "leave" => return self.leave(name),
            _ => {}
        }
        let payload = match verb {
            "say" => SpatialChat {
                text: rest.to_owned(),
                ..Default::default()
            }
            .into(),
            "emote" => EmoteAction {
                emote: rest.to_owned(),
                ..Default::default()
            }
            .into(),
            "posture" => PostureChange {
                posture: posture_from_name(rest)
                    .with_context(|| format!("there is no posture `{rest}`"))?
                    .into(),
                ..Default::default()
            }
            .into(),
            "use" => {
                let (entity_id, thing) = self.thing(name, rest)?;
                let title = &thing.name;
                ensure!(!thing.use_label.is_empty(), "nobody can use `{title}`");
                SceneFrame::Used(SceneEntityUsed { entity_id }).into()
            }
            "pick" | "ok" | "cancel" => self.answer(verb, name, rest)?.into(),
            "command" => {
                let intent = self.command(rest)?;
                // As an Origin Adapter does, which does not ask about what a rule blocks.
                let mut rules = self.visitor(name)?.rules.iter();
                let blocks = rules
                    .find(|rule| rule.block && rule.covers(&intent.command, &intent.command_tags));
                if let Some(notice) = blocks.map(|rule| rule.notice.clone()) {
                    let line =
                        format!("{name}'s galaxy blocks it by a rule of the Space: {notice}");
                    return self.line(&line);
                }
                HookFrame::CommandIntent(intent).into()
            }
            "trigger" => {
                let (trigger, data_json) = with_json(rest)?;
                self.last_hook += 1;
                HookFrame::OriginTrigger(OriginTrigger {
                    hook_id: self.last_hook,
                    name: trigger.to_owned(),
                    data_json,
                })
                .into()
            }
            "event" => {
                let (event, data_json) = with_json(rest)?;
                GalaxyEvent {
                    name: event.to_owned(),
                    data_json,
                }
                .into()
            }
            "reply" | "fail" => {
                let ok = verb == "reply";
                // Whoever mistypes the answer can still give it.
                let data_json = if ok {
                    json_object(rest)?
                } else {
                    String::new()
                };
                self.visitor(name)?;
                let calls = self
                    .visitors
                    .get_mut(name)
                    .map(|visitor| &mut visitor.calls);
                let trial = &self.trial;
                let call_id = calls.and_then(|calls| {
                    calls.retain(|call_id| trial.awaits_call(*call_id));
                    calls.pop_front()
                });
                let call_id = call_id
                    .with_context(|| format!("nobody waits for an answer of {name}'s galaxy"))?;
                let reply = OriginReply {
                    call_id,
                    ok,
                    error: if ok { String::new() } else { rest.to_owned() },
                    data_json,
                };
                HookFrame::OriginReply(reply).into()
            }
            _ => bail!("there is no action `{verb}`. `shared-core space actions` lists them"),
        };
        self.send(name, payload)
    }

    fn visitor(&self, name: &str) -> Result<&Visitor> {
        let visitor = self.visitors.get(name).filter(|visitor| !visitor.is_gone);
        visitor.with_context(|| format!("{name} is not in the Space"))
    }

    fn visitor_mut(&mut self, name: &str) -> Result<&mut Visitor> {
        let visitor = self.visitors.get_mut(name);
        let visitor = visitor.filter(|visitor| !visitor.is_gone);
        visitor.with_context(|| format!("{name} is not in the Space"))
    }

    fn send(&mut self, name: &str, payload: Payload) -> Result<()> {
        let visitor = self.visitor(name)?;
        let (galaxy, visit_id) = (visitor.galaxy.clone(), visitor.visit_id);
        Ok(self.trial.send(&galaxy, visit_id, payload)?)
    }

    /// Everything that a galaxy can support of what the Space uses, except for some.
    fn support(&self, galaxy: &str, without: &BTreeSet<&str>) -> (GalaxySupport, ClientSupport) {
        let SpaceRequirements {
            requires,
            asset_packs,
            optional,
            spectators,
        } = &self.requirements;
        let used = requires.iter().chain(spectators.iter().flatten());
        let used = used.chain(
            optional
                .iter()
                .flat_map(|(id, takes)| takes.iter().chain([id])),
        );
        let ids: BTreeSet<RequirementId> = used
            .cloned()
            .chain([RequirementId::from(SYS_SPATIAL_V1)])
            .filter(|id| id.can_be_supported_by(galaxy) && !without.contains(id.as_str()))
            .collect();
        let packs = asset_packs.iter();
        let packs = packs.filter(|pack| !without.contains(pack.id.as_str()));
        let packs: Vec<_> = packs.collect();
        // Clients have the version that the Space asks for, which is the one whose contents are known.
        let hashes = packs.iter().flat_map(|pack| {
            let known = self.versions.get(&pack.id).cloned();
            let asked = pack.catalog_hash.clone().unwrap_or_default();
            let known = known.filter(|known| *known != asked);
            let claimed = known.into_iter().chain([asked]);
            claimed.map(|hash| (pack.id.to_string(), hash))
        });
        let client = ClientSupport {
            capabilities: ids.iter().map(ToString::to_string).collect(),
            asset_packs: hashes
                .map(|(pack_id, catalog_hash)| AssetPackClaim {
                    pack_id,
                    catalog_hash,
                })
                .collect(),
        };
        let packs = packs.iter().map(|pack| pack.id.clone());
        (GalaxySupport::new(ids, packs), client)
    }

    fn enter(&mut self, name: &str, rest: &str) -> Result<()> {
        let is_here = self.visitors.get(name).is_some_and(|known| !known.is_gone);
        ensure!(!is_here, "{name} is in the Space already");
        let mut words = rest.split_whitespace().peekable();
        let mut galaxy = None;
        let mut without = BTreeSet::new();
        while let Some(word) = words.next() {
            match word {
                "from" => galaxy = words.next(),
                "without" => {
                    while let Some(id) = words.next_if(|word| *word != "from") {
                        without.insert(id);
                    }
                }
                _ => bail!("`enter NAME [from GALAXY] [without ID ...]`"),
            }
        }
        for id in &without {
            let is_id = RequirementId::parse(id).is_ok() || AssetPackId::parse(id).is_ok();
            ensure!(
                is_id,
                "`{id}` is not the ID of anything that a Space can use"
            );
        }
        let galaxy = galaxy.map_or_else(|| self.usual_galaxy(), str::to_owned);
        let (support, client) = self.support(&galaxy, &without);
        self.trial.connect(&galaxy, support);
        let shell = CharacterShell {
            canonical_character_id: name.to_owned(),
            origin_galaxy_id: galaxy.clone(),
            display_name: name.to_owned(),
            species_template: "object/creature/player/shared_human_female.iff".to_owned(),
            scale: 1.0,
            ..Default::default()
        };
        let answer = self.trial.enter(shell, client)?;
        if let Some(refusal) = answer.rejection {
            self.trial.take();
            bail!("{name} cannot enter: {}", refusal.message);
        }
        let is_spectator = answer.role == i32::from(VisitRole::Spectator);
        let visitor = Visitor {
            galaxy: galaxy.clone(),
            visit_id: answer.visit_id,
            windows: Vec::new(),
            calls: VecDeque::new(),
            rules: Vec::new(),
            last_move: 0,
            sees_things: answer.shows_objects,
            is_gone: false,
        };
        self.visitors.insert(name.to_owned(), visitor);
        // Whoever is shown the scene on entry is shown it as it is. Others change nothing about it.
        if answer.shows_objects {
            self.things.clear();
            for entity in &answer.entities {
                self.see(entity);
            }
        }
        let place = self.told_place(&answer.transform.unwrap_or_default());
        let role = if is_spectator { " to watch" } else { "" };
        self.line(&format!("{name} of {galaxy} enters{role}, at {place}"))
    }

    fn leave(&mut self, name: &str) -> Result<()> {
        let visit_id = self.visitor(name)?.visit_id;
        self.send(name, LeaveSpace {}.into())?;
        self.show()?;
        // The Shared Core tells only those who stay, so nobody hears of the last one.
        if self.trial.place(visit_id).is_none() && self.has_left(name) {
            self.line(&format!("{name} leaves"))?;
        }
        Ok(())
    }

    /// The galaxy that visitors come from if nothing is said about it: the one with a module that the
    /// Space cannot do without, or any.
    fn usual_galaxy(&self) -> String {
        let required = self.requirements.requires.iter();
        let mut bound = required.filter(|id| !id.can_be_supported_by(SOME_GALAXY));
        let publisher = bound.find_map(|id| id.publisher());
        publisher.unwrap_or(SOME_GALAXY).to_owned()
    }

    fn see(&mut self, entity: &sg_proto::SceneEntity) {
        let thing = Thing {
            name: entity.name.clone(),
            use_label: entity.use_label.clone(),
            place: entity.transform.unwrap_or_default(),
        };
        self.things.insert(entity.entity_id, thing);
    }

    /// The things that a visitor is shown, by id.
    fn things_of<'a>(&'a self, visitor: &Visitor) -> impl Iterator<Item = (u64, &'a Thing)> {
        let sees_things = visitor.sees_things;
        let things = self.things.iter().filter(move |_| sees_things);
        things.map(|(id, thing)| (*id, thing))
    }

    /// The nearest thing that is called this, by its id in the scene or its name.
    fn thing(&self, visitor: &str, called: &str) -> Result<(u64, &Thing)> {
        ensure!(!called.is_empty(), "say what object");
        let visitor = self.visitor(visitor)?;
        let here = self.trial.place(visitor.visit_id).unwrap_or_default();
        let is_called = |id: u64, thing: &Thing| {
            let in_scene = |(known, name): &(u64, String)| *known == id && name == called;
            thing.name.eq_ignore_ascii_case(called) || self.scene_ids.iter().any(in_scene)
        };
        let things = self.things_of(visitor);
        let found = things.filter(|(id, thing)| is_called(*id, thing));
        let nearest = self.trial.scene(|scene| {
            let far = |place: &Transform| {
                let (a, b) = (on_map(scene, &here), on_map(scene, place));
                a.distance_3d(b)
            };
            let mut found = found.map(|(id, thing)| (id, far(&thing.place)));
            let first = found.next()?;
            let nearest = found.fold(first, |a, b| if b.1 < a.1 { b } else { a });
            Some(nearest.0)
        });
        let id = nearest.with_context(|| {
            let named = self.things_of(visitor);
            let named = named.map(|(_, thing)| thing.name.as_str());
            let named: BTreeSet<_> = named.filter(|name| !name.is_empty()).collect();
            let named: Vec<_> = named.into_iter().collect();
            format!("there is no `{called}` here, only: {}", named.join(", "))
        })?;
        Ok((id, &self.things[&id]))
    }

    fn look(&mut self, name: &str) -> Result<()> {
        let visitor = self.visitor(name)?;
        let here = self.trial.place(visitor.visit_id).unwrap_or_default();
        let mut lines = vec![format!("{name} is at {}", self.told_place(&here))];
        let far = |place: &Transform| {
            self.trial
                .scene(|scene| on_map(scene, &here).distance_3d(on_map(scene, place)))
        };
        let things = self.things_of(visitor).map(|(_, thing)| thing);
        let usable = things.filter(|thing| !thing.use_label.is_empty());
        let mut usable: Vec<_> = usable.map(|thing| (far(&thing.place), thing)).collect();
        usable.sort_by(|a, b| a.0.total_cmp(&b.0));
        for (metres, thing) in usable {
            let Thing {
                name, use_label, ..
            } = thing;
            lines.push(format!("  {name}: \"{use_label}\", {metres:.0} m away"));
        }
        lines.iter().try_for_each(|line| self.line(line))
    }

    /// Goes straight to a place, at a run.
    fn walk(&mut self, name: &str, goal: &str) -> Result<()> {
        let (goal, stop_short) = match read_place(goal) {
            Some((x, z, cell)) => {
                let visit_id = self.visitor(name)?.visit_id;
                let here = self.trial.place(visit_id).unwrap_or_default();
                let place = self.trial.scene(|scene| {
                    let cell_id = cell.map_or(Ok(0), |cell| cell_called(scene, cell))?;
                    let y = floor(scene, cell_id, x, z);
                    if let Some(cell) = cell {
                        ensure!(y.is_some(), "`{cell}` has no floor at {x} {z}");
                    }
                    let y = y.unwrap_or(here.y);
                    anyhow::Ok(Transform {
                        cell_id,
                        x,
                        y,
                        z,
                        yaw: 0.0,
                    })
                })?;
                (place, 0.0)
            }
            None => (self.thing(name, goal)?.1.place, CLOSE),
        };
        let visit_id = self.visitor(name)?.visit_id;
        let begun = self.trial.elapsed();
        for _ in 0..MAX_STEPS {
            let here = self.trial.place(visit_id);
            let here = here.with_context(|| format!("{name} is not in the Space any more"))?;
            let next = self.trial.scene(|scene| {
                let reach = scene.collision.metadata.max_run_speed * STEP.as_secs_f32();
                step(scene, &here, &goal, reach, stop_short)
            });
            let target = match next {
                Step::To(target) => target,
                Step::Arrived => {
                    let took = (self.trial.elapsed() - begun).as_secs_f64();
                    let place = self.told_place(&here);
                    return self.line(&format!("{name} is at {place} after {took:.1} s"));
                }
                Step::Nowhere => bail!(
                    "{name} gets no further than {}: there is no floor to go on",
                    self.told_place(&here)
                ),
            };
            // They take the time for a step first, so the last one leaves them where they wanted to be.
            self.trial.wait(STEP)?;
            let speed = self
                .trial
                .scene(|scene| scene.collision.metadata.max_run_speed);
            let visitor = self.visitor_mut(name)?;
            visitor.last_move += 1;
            let intent = MoveIntent {
                client_seq: visitor.last_move,
                target: Some(target),
                speed,
            };
            self.send(name, intent.into())?;
            self.show()?;
            if self.refused.is_some() {
                return Ok(());
            }
            let there = self.trial.place(visit_id);
            let there = there.with_context(|| format!("{name} is not in the Space any more"))?;
            // On the map, since each building has coordinates of its own.
            let gone = self
                .trial
                .scene(|scene| on_map(scene, &here).distance_xz(on_map(scene, &there)));
            if gone < 0.001 {
                bail!("{name} gets no further than {}", self.told_place(&there));
            }
        }
        let place = self.trial.place(visit_id).unwrap_or_default();
        let place = self.told_place(&place);
        bail!("{name} has not arrived after {MAX_STEPS} steps, and is at {place}")
    }

    fn answer(&mut self, verb: &str, name: &str, rest: &str) -> Result<SuiResponse> {
        let visitor = self.visitor_mut(name)?;
        let window = visitor.windows.last();
        let window = window.with_context(|| format!("{name} has no open window"))?;
        let is_list = window.kind == i32::from(SuiKind::ListBox);
        let is_input = window.kind == i32::from(SuiKind::InputBox);
        let mut response = SuiResponse {
            sui_id: window.sui_id,
            button: SuiButton::Ok.into(),
            ..Default::default()
        };
        match verb {
            "cancel" => response.button = SuiButton::Cancel.into(),
            "pick" => {
                ensure!(is_list, "`{}` is no list to pick from", window.title);
                let by_number = rest.parse::<usize>().ok();
                let by_number = by_number.and_then(|row| row.checked_sub(1));
                let by_number = by_number.filter(|row| *row < window.items.len());
                let row = by_number.or_else(|| {
                    let mut items = window.items.iter();
                    items.position(|item| item.to_lowercase().contains(&rest.to_lowercase()))
                });
                let row = row.filter(|_| !rest.is_empty());
                let row = row.with_context(|| format!("`{}` has no row `{rest}`", window.title))?;
                response.selected_index = Some(row as u32);
            }
            _ => {
                ensure!(is_input || rest.is_empty(), "there is nothing to type into");
                response.input_text = rest.to_owned();
            }
        }
        visitor.windows.pop();
        Ok(response)
    }

    fn command(&mut self, rest: &str) -> Result<CommandIntent> {
        let (words, args_json) = with_json(rest)?;
        let mut words = words.split_whitespace();
        let command = words.next().context("say which command")?.to_owned();
        self.last_hook += 1;
        let mut intent = CommandIntent {
            hook_id: self.last_hook,
            command,
            args_json,
            ..Default::default()
        };
        while let Some(word) = words.next() {
            if let Some(tag) = word.strip_prefix('#') {
                intent.command_tags.push(tag.to_owned());
                continue;
            }
            ensure!(
                word == "at",
                "`command NAME COMMAND [#TAG ...] [at OTHER] [{{JSON}}]`"
            );
            let other = words.next().context("say at whom")?;
            intent.target_visit_id = self.visitor(other)?.visit_id;
        }
        Ok(intent)
    }

    // -------------------------------------------------------------- What comes of it

    /// Writes a line, and remembers it for `expect`.
    fn line(&mut self, line: &str) -> Result<()> {
        writeln!(
            self.out,
            "[{:8.1}] {line}",
            self.trial.elapsed().as_secs_f64()
        )?;
        self.lines.push(line.to_owned());
        Ok(())
    }

    /// Writes down what has happened since the last time.
    fn show(&mut self) -> Result<()> {
        for seen in self.trial.take() {
            match seen {
                Seen::Logged {
                    package,
                    message,
                    failed,
                } => {
                    self.scripts_failed |= failed;
                    let what = if failed { "SCRIPT ERROR" } else { "log" };
                    self.line(&format!("{what} {package}: {message}"))?;
                }
                Seen::Sent { visit_id, payload } => self.show_sent(visit_id, payload)?,
            }
        }
        Ok(())
    }

    fn name_of(&self, visit_id: u64) -> String {
        let mut visitors = self.visitors.iter();
        let found = visitors.find(|(_, visitor)| visitor.visit_id == visit_id);
        found.map_or_else(|| "somebody".to_owned(), |(name, _)| name.clone())
    }

    fn names_of(&self, visit_ids: &[u64]) -> String {
        let names: Vec<_> = visit_ids.iter().map(|id| self.name_of(*id)).collect();
        names.join(", ")
    }

    /// What a visitor or an object is called.
    fn who(&self, visit_id: u64, entity_id: u64) -> String {
        if visit_id != 0 {
            return self.name_of(visit_id);
        }
        let thing = self.things.get(&entity_id).map(|thing| thing.name.as_str());
        match thing.filter(|name| !name.is_empty()) {
            Some(name) => format!("`{name}`"),
            None => format!("object {entity_id}"),
        }
    }

    fn told_place(&self, place: &Transform) -> String {
        let Transform { cell_id, x, z, .. } = place;
        let cell = self.trial.scene(|scene| {
            let building = scene.collision.building_of(*cell_id)?;
            let name = building.cell_names.get(&(cell_id - building.first_cell));
            let name = name.map_or_else(|| cell_id.to_string(), Clone::clone);
            Some(match building.id.as_str() {
                "" => name,
                id => format!("{id}/{name}"),
            })
        });
        let cell = cell.map(|cell| format!(" in {cell}"));
        format!("{x:.1} {z:.1}{}", cell.unwrap_or_default())
    }

    fn show_sent(&mut self, visit_id: u64, payload: Payload) -> Result<()> {
        let name = self.name_of(visit_id);
        let line = match payload {
            Payload::SuiOpen(window) => {
                let mut line = format!("{name} sees a window, \"{}\"", window.title);
                if !window.prompt.is_empty() {
                    line += &format!(": {}", window.prompt);
                }
                for (row, item) in (1..).zip(&window.items) {
                    line += &format!("\n             {row}. {item}");
                }
                if let Some(visitor) = self.visitors.get_mut(&name) {
                    visitor.windows.push(window);
                }
                line
            }
            Payload::SuiClose(closed) => {
                let Some(visitor) = self.visitors.get_mut(&name) else {
                    return Ok(());
                };
                let windows = &mut visitor.windows;
                let at = windows.iter().position(|w| w.sui_id == closed.sui_id);
                let Some(at) = at else { return Ok(()) };
                let title = windows.remove(at).title;
                format!("the window \"{title}\" of {name} closes")
            }
            Payload::SpatialChat(chat) => {
                let who = self.names_of(&chat.recipient_visit_ids);
                format!("{name} says \"{}\", heard by {who}", chat.text)
            }
            Payload::EmoteAction(emote) => format!("{name} makes the emote `{}`", emote.emote),
            Payload::PostureChange(change) => {
                let posture = change.posture.try_into().unwrap_or_default();
                format!("{name} is {} now", posture_name(posture))
            }
            Payload::MoveCorrection(correction) => {
                let place = self.told_place(&correction.transform.unwrap_or_default());
                let reason = match MoveRejection::try_from(correction.reason) {
                    Ok(MoveRejection::Blocked) => "something is in the way",
                    Ok(MoveRejection::OffFloor) => "there is no floor to go on",
                    Ok(MoveRejection::TooFast) => "that is too fast",
                    _ => "a script does not let them",
                };
                let line = format!("{name} is held at {place}: {reason}");
                self.refused.get_or_insert_with(|| line.clone());
                line
            }
            Payload::VisitorKicked(kicked) => {
                self.has_left(&name);
                format!("{name} is sent home: {}", kicked.reason)
            }
            Payload::VisitorLeft(_) => {
                let was_here = self.has_left(&name);
                if !was_here {
                    return Ok(());
                }
                format!("{name} leaves")
            }
            Payload::ErrorResponse(error) => {
                let line = format!("{name}'s galaxy is refused: {}", error.message);
                self.refused.get_or_insert_with(|| line.clone());
                line
            }
            Payload::SpaceNotification(told) => {
                let facts = serde_json::to_string(&told.facts)?;
                let to = &told.canonical_character_id;
                format!("{to}'s galaxy hears of `{}` {facts}", told.name)
            }
            Payload::ModuleFrame(frame) => {
                for line in self.frame_lines(&name, &frame) {
                    self.line(&line)?;
                }
                return Ok(());
            }
            _ => return Ok(()),
        };
        self.line(&line)
    }

    fn has_left(&mut self, name: &str) -> bool {
        let visitor = self.visitors.get_mut(name);
        visitor.is_some_and(|visitor| !std::mem::replace(&mut visitor.is_gone, true))
    }

    fn frame_lines(&mut self, name: &str, frame: &ModuleFrame) -> Vec<String> {
        if let Some(Ok(frame)) = SceneFrame::decode(frame) {
            return self.scene_lines(frame);
        }
        if let Some(Ok(frame)) = DisplayFrame::decode(frame) {
            return self.display_lines(frame);
        }
        if let Some(Ok(frame)) = HookFrame::decode(frame) {
            return self.hook_lines(name, frame);
        }
        Vec::new()
    }

    fn scene_lines(&mut self, frame: SceneFrame) -> Vec<String> {
        let to = self.names_of(frame.recipients());
        let line = match frame {
            SceneFrame::Shown(shown) => {
                let entity = shown.entity.unwrap_or_default();
                let was = self.things.get(&entity.entity_id);
                let was = was.map(|thing| (thing.name.clone(), thing.use_label.clone()));
                self.see(&entity);
                let who = self.who(0, entity.entity_id);
                match was {
                    // Everybody is shown it, each galaxy apart.
                    Some(was) if was == (entity.name.clone(), entity.use_label.clone()) => {
                        return Vec::new()
                    }
                    Some(_) => match entity.use_label.as_str() {
                        "" => format!("{who} is there, with nothing to use"),
                        label => format!("{who} is there, to \"{label}\""),
                    },
                    None => {
                        let place = self.told_place(&entity.transform.unwrap_or_default());
                        format!("{who} appears at {place}")
                    }
                }
            }
            SceneFrame::Moved(moved) => {
                let place = moved.transform.unwrap_or_default();
                let Some(thing) = self.things.get_mut(&moved.entity_id) else {
                    return Vec::new();
                };
                if std::mem::replace(&mut thing.place, place) == place {
                    return Vec::new();
                }
                let place = self.told_place(&place);
                format!("{} goes to {place}", self.who(0, moved.entity_id))
            }
            SceneFrame::Removed(removed) => {
                let who = self.who(0, removed.entity_id);
                if self.things.remove(&removed.entity_id).is_none() {
                    return Vec::new();
                }
                format!("{who} is gone")
            }
            SceneFrame::Notice(notice) => format!("{to} reads: {}", notice.text),
            SceneFrame::Performance(shown) => {
                let who = match (shown.visit_id, shown.entity_id, &shown.transform) {
                    (0, 0, Some(place)) => format!("at {}", self.told_place(place)),
                    (0, 0, None) => "nobody in particular".to_owned(),
                    (visit_id, entity_id, _) => self.who(visit_id, entity_id),
                };
                let mut lines = Vec::new();
                if !shown.speech.is_empty() {
                    lines.push(format!("{to} hears {who} say: {}", shown.speech));
                }
                if !shown.animation.is_empty() {
                    let animation = shown.animation;
                    lines.push(format!("{to} sees {who} do `{animation}`"));
                }
                if !shown.sound.is_empty() {
                    lines.push(format!("{to} hears {} ({who})", shown.sound));
                }
                if !shown.effect.is_empty() {
                    lines.push(format!("{to} sees {} ({who})", shown.effect));
                }
                return lines;
            }
            SceneFrame::Used(_) => return Vec::new(),
        };
        vec![line]
    }

    fn display_lines(&self, frame: DisplayFrame) -> Vec<String> {
        let to = self.names_of(frame.recipients());
        match frame {
            DisplayFrame::AttributesShown(shown) => {
                let who = self.who(shown.visit_id, shown.entity_id);
                let lines = shown.attributes.into_iter().map(|attribute| {
                    let name = match attribute.label.as_str() {
                        "" => &attribute.name,
                        label => label,
                    };
                    if attribute.removed {
                        return format!("{to} sees no {name} of {who} any more");
                    }
                    let (current, maximum) = (attribute.current, attribute.maximum);
                    format!("{to} sees {name} of {who}: {current} of {maximum}")
                });
                lines.collect()
            }
            DisplayFrame::StateShown(shown) => {
                let who = self.who(shown.visit_id, shown.entity_id);
                let state = &shown.name;
                let line = match (shown.active, shown.seconds > 0.0) {
                    (true, true) => format!("{who} is `{state}` for {} s", shown.seconds),
                    (true, false) => format!("{who} is `{state}`"),
                    (false, _) => format!("{who} is not `{state}` any more"),
                };
                vec![format!("{to} sees that {line}")]
            }
            DisplayFrame::FlyText(shown) => {
                let who = self.who(shown.visit_id, shown.entity_id);
                vec![format!("{to} sees \"{}\" rise from {who}", shown.text)]
            }
            DisplayFrame::ActionShown(shown) => {
                let actor = self.who(shown.actor_visit_id, shown.actor_entity_id);
                let mut line = format!("{to} sees {actor} act");
                if (shown.target_visit_id, shown.target_entity_id) != (0, 0) {
                    let target = self.who(shown.target_visit_id, shown.target_entity_id);
                    line += &format!(" on {target}");
                }
                let looks = [
                    shown.animation,
                    shown.reaction,
                    shown.travel_effect,
                    shown.effect,
                ];
                let looks: Vec<_> = looks.into_iter().filter(|look| !look.is_empty()).collect();
                vec![format!("{line}: {}", looks.join(", "))]
            }
        }
    }

    fn hook_lines(&mut self, name: &str, frame: HookFrame) -> Vec<String> {
        let line = match frame {
            HookFrame::OriginRules(set) => {
                let to = self.names_of(&set.recipient_visit_ids);
                for visitor in self.visitors.values_mut() {
                    if set.recipient_visit_ids.contains(&visitor.visit_id) {
                        visitor.rules.clone_from(&set.rules);
                    }
                }
                let rules = set.rules.len();
                let rules = match rules {
                    0 => "no rules".to_owned(),
                    1 => "1 rule".to_owned(),
                    _ => format!("{rules} rules"),
                };
                format!("the galaxy of {to} goes by {rules} of the Space")
            }
            HookFrame::HookVerdict(verdict) => {
                let changed = match verdict.data_json.as_str() {
                    "" => String::new(),
                    changes => format!(" with {changes}"),
                };
                match verdict.allowed {
                    true => format!("{name}'s galaxy may go ahead{changed}"),
                    false => format!("{name}'s galaxy may not go ahead"),
                }
            }
            HookFrame::OriginCall(call) => {
                self.await_answer(name, call.call_id);
                let OriginCall {
                    operation,
                    args_json,
                    module_id,
                    ..
                } = call;
                format!("{name}'s galaxy is asked by {module_id} for `{operation}` {args_json}")
            }
            HookFrame::TableLookup(lookup) => {
                self.await_answer(name, lookup.call_id);
                let (table, row) = (lookup.table, lookup.row);
                format!("{name}'s galaxy is asked for the row `{row}` of `{table}`")
            }
            _ => return Vec::new(),
        };
        vec![line]
    }

    fn await_answer(&mut self, name: &str, call_id: u64) {
        if let Some(visitor) = self.visitors.get_mut(name) {
            visitor.calls.push_back(call_id);
        }
    }

    /// Ends the Space, and says what its scripts still did.
    pub fn end(mut self) -> Result<bool> {
        for seen in self.trial.end() {
            if let Seen::Logged {
                package,
                message,
                failed: true,
            } = seen
            {
                self.scripts_failed = true;
                writeln!(self.out, "SCRIPT ERROR {package}: {message}")?;
            }
        }
        Ok(!self.scripts_failed)
    }
}

fn first_word(text: &str) -> (&str, &str) {
    let text = text.trim();
    let (word, rest) = text.split_once(char::is_whitespace).unwrap_or((text, ""));
    (word, rest.trim())
}

/// Splits off the JSON object at the end of a line.
fn with_json(text: &str) -> Result<(&str, String)> {
    let Some(at) = text.find('{') else {
        return Ok((text.trim(), String::new()));
    };
    let (words, json) = text.split_at(at);
    Ok((words.trim(), json_object(json)?))
}

/// Checks that a text is a JSON object and nothing else.
fn json_object(text: &str) -> Result<String> {
    let value: serde_json::Map<String, serde_json::Value> =
        serde_json::from_str(text).with_context(|| format!("`{text}` is not a JSON object"))?;
    Ok(serde_json::Value::Object(value).to_string())
}

/// Reads `X Z` or `X Z in CELL`.
fn read_place(text: &str) -> Option<(f32, f32, Option<&str>)> {
    let (x, rest) = first_word(text);
    let (z, rest) = first_word(rest);
    let cell = match rest {
        "" => None,
        _ => Some(rest.strip_prefix("in ")?.trim()),
    };
    Some((x.parse().ok()?, z.parse().ok()?, cell))
}

fn cell_called(scene: &Scene, name: &str) -> Result<u32> {
    if let Ok(cell_id) = name.parse() {
        return Ok(cell_id);
    }
    let (building, cell) = match name.split_once('/') {
        Some((building, cell)) => (Some(building), cell),
        None => (None, name),
    };
    let buildings = scene.collision.buildings.iter();
    let mut buildings = buildings.filter(|known| building.is_none_or(|id| known.id == id));
    let found = buildings.find_map(|known| known.cell_named(cell));
    found.with_context(|| format!("there is no cell `{name}`"))
}

fn on_map(scene: &Scene, place: &Transform) -> Vec3 {
    let position = Vec3::new(place.x, place.y, place.z);
    let there = scene.collision.on_map(place.cell_id, position);
    there.unwrap_or(position)
}

/// The height of the ground or floor.
fn floor(scene: &Scene, cell_id: u32, x: f32, z: f32) -> Option<f32> {
    match &scene.collision.outside {
        Outside::Ground(ground) if cell_id == 0 => {
            let height = ground.height(x, z)?;
            Some(ground.water.map_or(height, |water| water.max(height)))
        }
        _ => scene.collision.floor(cell_id, x, z),
    }
}

/// How somebody goes on who walks to a goal.
enum Step {
    To(Transform),
    /// They are there.
    Arrived,
    /// There is nothing to stand on ahead.
    Nowhere,
}

/// The next step straight to a goal.
fn step(scene: &Scene, here: &Transform, goal: &Transform, reach: f32, stop_short: f32) -> Step {
    let (from, to) = (on_map(scene, here), on_map(scene, goal));
    let far = from.distance_xz(to);
    let left = far - stop_short;
    if left < 0.05 {
        return Step::Arrived;
    }
    let part = (reach.min(left) / far).min(1.0);
    let next = Vec3::new(
        from.x + (to.x - from.x) * part,
        from.y + (to.y - from.y) * part,
        from.z + (to.z - from.z) * part,
    );
    let yaw = (to.x - from.x).atan2(to.z - from.z);
    // The cells that the step can end in: a floor there that is about as high.
    let buildings = scene.collision.buildings.iter();
    let cells = buildings.flat_map(|building| {
        let local = building.placement.from_map(next);
        building.cell_names.keys().filter_map(move |cell| {
            let cell_id = building.first_cell + cell;
            let y = scene.collision.floor(cell_id, local.x, local.z)?;
            let place = Transform {
                cell_id,
                x: local.x,
                y,
                z: local.z,
                yaw: yaw - building.placement.yaw,
            };
            ((y - local.y).abs() < 2.5).then_some(place)
        })
    });
    let rank = |place: &Transform| {
        let is_goal = place.cell_id == goal.cell_id;
        (is_goal, place.cell_id == here.cell_id)
    };
    if let Some(inside) = cells.max_by_key(rank) {
        return Step::To(inside);
    }
    if scene.collision.outside == Outside::Closed {
        return Step::Nowhere;
    }
    Step::To(Transform {
        cell_id: 0,
        x: next.x,
        y: floor(scene, 0, next.x, next.z).unwrap_or(next.y),
        z: next.z,
        yaw,
    })
}
