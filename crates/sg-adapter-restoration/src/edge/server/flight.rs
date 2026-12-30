//! Visitors who fly, for game clients in space.
//!
//! A client flies its own ship and says ten times a second where it is. The server can put it
//! somewhere with a teleport, which stops the ship and which the client acknowledges. Everyone else
//! is a ship with a pilot in it.

use sg_proto::{
    AttributesShown, FlightCorrection, FlightFrame, FlightIntent, FlightPose, FlightState,
    Rotation, SceneEntityMoved, ShipLook, ShotIntent, ShotShown, Vector3,
};

use super::*;
use crate::dialect::Gauges;
use crate::edge::scene::{create_ship, ShipView};
use crate::presentation::PresentedObject;
use crate::ship::Ship;
use crate::wire::{
    CreateProjectileMessage, DeltasMessage, PackedPosition, PackedRotation, PackedVelocity, Ship3,
    Ship6, ShipUpdateTransformMessage, NO_COMPONENT,
};

/// How a visitor flies, as the Shared Core tells it.
#[derive(Clone, Debug)]
pub(super) struct KnownFlight {
    pub pose: FlightPose,
    pub ship: Option<ShipLook>,
}

/// The seat of a pilot whose client is connected here.
pub(super) struct Helm {
    pub oid: u64,
    ship: Ship,
    looks: PresentedObject,
    speed: f32,
    /// What the Shared Core counts its corrections by.
    placement: u32,
    /// The teleport that the client has yet to acknowledge. Until then it speaks of the old place.
    pub teleport: Option<i32>,
    last_move: u64,
    /// Whether the Shared Core was told what the ship is, unless it did not take in the flight that
    /// said so.
    told_ship: bool,
    last_shot: u64,
}

fn vec3(Vector3 { x, y, z }: Vector3) -> [f32; 3] {
    [x, y, z]
}

fn flight_of(ship_id: u16, pose: &FlightPose, sync_stamp: u32) -> GameMessage {
    ShipUpdateTransformMessage {
        ship_id,
        rotation: PackedRotation::pack(pose.rotation.unwrap_or(Rotation::NONE)),
        position: PackedPosition::pack(pose.position.unwrap_or_default()),
        velocity: PackedVelocity::pack(pose.velocity.unwrap_or_default()),
        sync_stamp,
        ..Default::default()
    }
    .to_message()
}

impl<D: ClientDialect> Server<D> {
    /// The seat of a character who enters a scene in space, or why the client cannot fly there.
    /// `None` for one who does not fly.
    pub(super) fn helm(
        &self,
        entered: &EnteredVisit,
        presenter: &Presenter,
        oids: oid::VisitorOids,
    ) -> Result<Option<Helm>, String> {
        let is_space = self.scenes.of(&entered.space_id).is_space();
        if entered.flight_speed <= 0.0 || !is_space {
            return Ok(None);
        }
        let character = self.characters.get(&entered.canonical_character_id);
        let ship = character.and_then(|character| character.ship.as_ref());
        let ship = ship.unwrap_or(&self.config.ship).clone();
        let looks = presenter.present_ship(&ship.look).ok_or_else(|| {
            let ShipLook {
                template_path,
                asset_pack_id,
                ..
            } = &ship.look;
            format!("the game client does not have the ship `{template_path}` of `{asset_pack_id}`")
        })?;
        Ok(Some(Helm {
            oid: oids.ship(),
            looks,
            ship,
            speed: entered.flight_speed,
            placement: 0,
            teleport: None,
            last_move: 0,
            told_ship: false,
            last_shot: 0,
        }))
    }

    /// Creates the ship of the client's own character.
    pub(super) fn own_ship(&mut self, helm: &Helm, at: &Transform) -> Option<ShipView> {
        Some(ShipView {
            oid: helm.oid,
            ship_id: self.ship_ids.assign(helm.oid)?,
            looks: helm.looks.clone(),
            components: helm.ship.components(),
            gauges: Gauges::default(),
            position: [at.x, at.y, at.z],
            rotation: Rotation::from_angles(at.yaw, 0.0, 0.0),
            speed: helm.speed,
        })
    }

    /// The ship of another visitor for the client at `addr`. A ship that the client does not have
    /// looks like its own. Only the weapons of pilots whose clients are connected here are known, so the
    /// ships of others have a plain one. `None` if there is none.
    pub(super) fn ship_of(&mut self, addr: SocketAddr, visit_id: u64) -> Option<ShipView> {
        let oid = self.oids.get(visit_id)?.ship();
        let flight = self.visitors.get(&visit_id)?.flight.clone()?;
        let Some(Client {
            stage: Stage::Visiting(visit),
            ..
        }) = self.clients.get(&addr)
        else {
            return None;
        };
        let helm = visit.helm.as_ref()?;
        let components = match self.helm_of(visit_id) {
            Some(pilot) => pilot.ship.components(),
            None => Ship::default().components(),
        };
        let known = flight.ship.as_ref();
        let looks = known.and_then(|ship| visit.presenter.present_ship(ship));
        let mut looks = looks.unwrap_or_else(|| helm.looks.clone());
        looks.name = known.map_or(String::new(), |ship| plain_name(&ship.name));
        Some(ShipView {
            oid,
            ship_id: self.ship_ids.assign(oid)?,
            looks,
            components,
            gauges: self.gauges.get(&oid).copied().unwrap_or_default(),
            position: vec3(flight.pose.position.unwrap_or_default()),
            rotation: flight.pose.rotation.unwrap_or(Rotation::NONE),
            speed: helm.speed,
        })
    }

    /// The seat of a visitor whose client is connected here and flies.
    fn helm_of(&self, visit_id: u64) -> Option<&Helm> {
        match &self.clients.get(&self.client_of(visit_id)?)?.stage {
            Stage::Visiting(visit) => visit.helm.as_ref(),
            _ => None,
        }
    }

    /// Whether a visitor flies, as far as is known. One of another galaxy may have yet to be heard of
    /// as a pilot.
    pub(super) fn may_fly(&self, space_id: &str, visit_id: u64) -> bool {
        let is_local = self.client_of(visit_id).is_some();
        self.scenes.of(space_id).is_space() && (!is_local || self.helm_of(visit_id).is_some())
    }

    /// The Shared Core did not take in something that a pilot did. That may have been the flight that
    /// said what the ship is, so the next one says it again. To hear it twice changes nothing.
    pub(super) fn ship_untold(&mut self, visit_id: u64) {
        let addr = self.client_of(visit_id);
        if let Some((visit, _)) = addr.and_then(|addr| self.visiting(addr)) {
            if let Some(helm) = &mut visit.helm {
                helm.told_ship = false;
            }
        }
    }

    // What a client does

    /// The client's own ship has flown on.
    pub(super) async fn flown(&mut self, from: SocketAddr, moved: &ShipUpdateTransformMessage) {
        let Some((visit, _)) = self.visiting(from) else {
            return;
        };
        let visit_id = visit.visit_id;
        let helm = visit.helm.as_mut().filter(|_| moved.ship_id == 0);
        let (Some(helm), Some(rotation)) = (helm, moved.rotation.unpack()) else {
            self.refused_actions += 1;
            return;
        };
        if helm.teleport.is_some() {
            return;
        }
        helm.last_move += 1;
        let is_told = std::mem::replace(&mut helm.told_ship, true);
        let velocity = moved.velocity.unpack();
        let intent = FlightFrame::FlightIntent(FlightIntent {
            client_seq: helm.last_move,
            placement: helm.placement,
            pose: Some(FlightPose {
                position: Some(moved.position.unpack()),
                rotation: Some(rotation),
                velocity: Some(velocity),
                throttle: (velocity.length() / helm.speed).min(1.0),
            }),
            ship: (!is_told).then(|| helm.ship.look.clone()),
        });
        self.link.send(visit_id, intent).await;
    }

    /// The client has fired a weapon of its own ship.
    pub(super) async fn fired(&mut self, from: SocketAddr, shot: &CreateProjectileMessage) {
        let Some((visit, _)) = self.visiting(from) else {
            return;
        };
        let visit_id = visit.visit_id;
        let helm = visit.helm.as_mut().filter(|_| shot.ship_id == 0);
        let mount = u32::try_from(shot.weapon_index).ok();
        let direction = shot.direction.unpack().normalized();
        let (Some(helm), Some(mount), Some(direction)) = (helm, mount, direction) else {
            self.refused_actions += 1;
            return;
        };
        helm.last_shot += 1;
        let component =
            Some(shot.targeted_component).filter(|slot| (0..NO_COMPONENT).contains(slot));
        let data = component.map(|slot| serde_json::json!({ "component": slot }).to_string());
        let shot = FlightFrame::ShotIntent(ShotIntent {
            shot_seq: helm.last_shot,
            weapon: helm.ship.weapon(mount),
            mount,
            origin: Some(shot.start.unpack()),
            direction: Some(direction),
            data_json: data.unwrap_or_default(),
            ..Default::default()
        });
        self.link.send(visit_id, shot).await;
    }

    // What the Shared Core says

    pub(super) fn flight_frame(&mut self, visit_id: u64, frame: FlightFrame) {
        match frame {
            FlightFrame::FlightCorrection(correction) => self.correct_flight(visit_id, &correction),
            FlightFrame::FlightState(state) => self.show_flight(state),
            FlightFrame::ShotShown(shot) => self.show_shot(&shot),
            // Only an Origin Adapter says these.
            FlightFrame::FlightIntent(_) | FlightFrame::ShotIntent(_) => {}
        }
    }

    fn correct_flight(&mut self, visit_id: u64, correction: &FlightCorrection) {
        let rejected = &mut self.rejected_moves;
        match correction.reason() {
            MoveRejection::Blocked => rejected.blocked += 1,
            MoveRejection::OffFloor => rejected.off_floor += 1,
            MoveRejection::TooFast => rejected.too_fast += 1,
            // The space has put the ship somewhere.
            MoveRejection::Unspecified => {}
        }
        let (Some(pose), Some(addr)) = (correction.pose, self.client_of(visit_id)) else {
            return;
        };
        let Some((visit, session)) = self.visiting(addr) else {
            return;
        };
        let Some(helm) = &mut visit.helm else {
            return;
        };
        visit.teleports = visit.teleports.wrapping_add(1).max(1);
        helm.placement = correction.placement;
        // Whatever flights are on their way from before this are dropped.
        helm.told_ship = false;
        helm.teleport = Some(visit.teleports);
        let teleport = ControllerData::Transform(DataTransform {
            sequence: visit.teleports,
            rotation: pose.rotation.unwrap_or(Rotation::NONE).into(),
            position: vec3(pose.position.unwrap_or_default()),
            ..Default::default()
        });
        session.send(&controller(helm.oid, teleport));
    }

    fn show_flight(&mut self, state: FlightState) {
        let (Some(known), Some(oids)) = (
            self.visitors.get_mut(&state.visit_id),
            self.oids.get(state.visit_id),
        ) else {
            return;
        };
        let pose = state.pose.unwrap_or_default();
        known.transform = pose.flattened();
        let before = known.flight.take();
        let ship = before.as_ref().and_then(|flight| flight.ship.clone());
        let is_new = state.ship.is_some() && state.ship != ship;
        known.flight = Some(KnownFlight {
            pose,
            ship: state.ship.or(ship),
        });
        let ship_id = self.ship_ids.get(oids.ship());
        let now = Instant::now();
        for recipient in state.recipient_visit_ids {
            let addr = self.client_of(recipient);
            let Some((visit, session)) = addr.and_then(|addr| self.visiting(addr)) else {
                continue;
            };
            if visit.ships.contains_key(&state.visit_id) && !is_new {
                if let Some(ship_id) = ship_id {
                    session.send(&flight_of(ship_id, &pose, session.clock(now)));
                }
            } else if visit.helm.is_some() && visit.shown.remove(&state.visit_id) {
                // The client learns of the ship, or of another one, along with its pilot.
                session.send(&destroy(oids.creature()));
                if visit.ships.remove(&state.visit_id).is_some() {
                    session.send(&destroy(oids.ship()));
                }
                visit.bar_changes.remove(&state.visit_id);
                visit
                    .awaited
                    .insert(state.visit_id, Posture::Unspecified.into());
            }
        }
    }

    fn show_shot(&mut self, shot: &ShotShown) {
        let shooter = match shot.entity_id {
            0 => self.oids.get(shot.visit_id).map(|oids| oids.ship()),
            id => {
                let mut known = shot.recipient_visit_ids.iter();
                let space = known.find_map(|id| self.visitors.get(id));
                let object = space.and_then(|v| self.objects.get(&v.space_id, id));
                object.map(|object| object.oid)
            }
        };
        let Some(ship_id) = shooter.and_then(|oid| self.ship_ids.get(oid)) else {
            return;
        };
        let now = Instant::now();
        for &recipient in &shot.recipient_visit_ids {
            if shot.entity_id != 0 && !self.can_see(recipient, shot.entity_id) {
                continue;
            }
            let addr = self.client_of(recipient);
            let Some((visit, session)) = addr.and_then(|addr| self.visiting(addr)) else {
                continue;
            };
            let Some(helm) = &visit.helm else {
                continue;
            };
            // The client takes the looks of the shot from the weapon in the ship that it shows.
            let mounts = match shot.entity_id {
                0 if shot.visit_id == recipient => helm.ship.weapons.len() as u32,
                0 => visit.ships.get(&shot.visit_id).copied().unwrap_or(0),
                _ => Ship::default().weapons.len() as u32,
            };
            if mounts == 0 {
                continue;
            }
            let shown = CreateProjectileMessage {
                ship_id,
                weapon_index: (shot.mount % mounts) as i8,
                projectile_index: 0,
                targeted_component: NO_COMPONENT,
                start: PackedPosition::pack(shot.origin.unwrap_or_default()),
                direction: CreateProjectileMessage::pack_direction(
                    shot.direction.unwrap_or_default(),
                ),
                sync_stamp: session.clock(now),
            };
            session.send(&shown.to_message());
        }
    }

    // Objects

    /// Whether a visitor's client has an object of the Shared Space where it is. It does not if the Shared
    /// Core shows it to others only, or if nothing here can stand for it, as for a ship on the ground.
    pub(super) fn can_see(&self, visit_id: u64, entity_id: u64) -> bool {
        let space = self
            .visitors
            .get(&visit_id)
            .map(|visitor| &visitor.space_id);
        let object = space.and_then(|space_id| self.objects.get(space_id, entity_id));
        object.is_some_and(|object| object.looks.is_some() && self.objects.sees(visit_id, object))
    }

    /// What tells a client of an object, if it has the template.
    pub(super) fn created(&mut self, space_id: &str, entity_id: u64) -> Vec<GameMessage> {
        let scene = self.scenes.of(space_id);
        let Some(object) = self.objects.get(space_id, entity_id) else {
            return Vec::new();
        };
        let Some(looks) = &object.looks else {
            return Vec::new();
        };
        let place = object.place();
        if looks.form != ObjectForm::Ship {
            return scene.object::<D>(object.oid, looks, &place, object.rotation());
        }
        let Some(ship_id) = self.ship_ids.assign(object.oid) else {
            tracing::warn!(
                space_id,
                entity_id,
                "too many ships to tell clients of another"
            );
            return Vec::new();
        };
        let ship = ShipView {
            oid: object.oid,
            ship_id,
            looks: looks.clone(),
            components: Ship::default().components(),
            gauges: self.gauges.get(&object.oid).copied().unwrap_or_default(),
            position: [place.x, place.y, place.z],
            rotation: object.rotation(),
            speed: 0.0,
        };
        let mut messages = Vec::new();
        create_ship::<D>(&mut messages, &ship, false);
        messages
    }

    pub(super) fn object_moved(&mut self, space_id: &str, moved: &SceneEntityMoved) {
        let recipients = moved.recipient_visit_ids.iter().copied();
        let recipients: Vec<u64> = recipients
            .filter(|visit_id| self.can_see(*visit_id, moved.entity_id))
            .collect();
        let to = moved.transform.unwrap_or_default();
        let entity_id = moved.entity_id;
        let known = self.objects.get(space_id, entity_id);
        let turned = known.is_some_and(|object| object.entity.orientation != moved.orientation);
        let object = self
            .objects
            .move_to(space_id, entity_id, to, moved.orientation);
        let Some(object) = object.filter(|object| object.looks.is_some()) else {
            return;
        };
        let oid = object.oid;
        if let Some(ship_id) = self.ship_ids.get(oid) {
            let pose = FlightPose {
                position: Some(Vector3::new(to.x, to.y, to.z)),
                rotation: Some(object.rotation()),
                ..Default::default()
            };
            let now = Instant::now();
            for recipient in recipients {
                let addr = self.client_of(recipient);
                if let Some((_, session)) = addr.and_then(|addr| self.visiting(addr)) {
                    session.send(&flight_of(ship_id, &pose, session.clock(now)));
                }
            }
        } else if turned {
            // Clients can only turn a thing to its side as long as it is new.
            let mut messages = vec![destroy(oid)];
            messages.extend(self.created(space_id, entity_id));
            // It counts as turned only once, whomever the Shared Core tells first.
            self.tell_of(space_id, entity_id, &messages);
        } else {
            let scene = self.scenes.of(space_id);
            let message = scene.moved::<D>(oid, &to, moved.speed, object.moves);
            self.tell_clients(&recipients, &[message]);
        }
    }

    // Gauges

    /// Shows `recipients` the attributes that a client has a gauge of for ships, and keeps them for
    /// whoever is told of the ship later. Returns the names of those.
    pub(super) fn show_gauges(
        &mut self,
        ship: u64,
        shown: &AttributesShown,
        recipients: &[u64],
    ) -> Vec<String> {
        let mut gauges = self.gauges.get(&ship).copied().unwrap_or_default();
        let whole = Gauges::default();
        let mut names = Vec::new();
        for attribute in &shown.attributes {
            let value = match attribute.removed {
                true => whole.hull,
                false => (attribute.current, attribute.maximum),
            };
            match attribute.name.as_str() {
                "hull" => gauges.hull = value,
                "shield_front" => gauges.shield_front = value,
                "shield_back" => gauges.shield_back = value,
                "shield" => (gauges.shield_front, gauges.shield_back) = (value, value),
                _ => continue,
            }
            names.push(attribute.name.clone());
        }
        if names.is_empty() {
            return names;
        }
        self.gauges.insert(ship, gauges);
        let shared = [
            ("hull_max", gauges.hull.1),
            ("hull", gauges.hull.0),
            ("shield_front_max", gauges.shield_front.1),
            ("shield_back_max", gauges.shield_back.1),
        ];
        let shared = shared
            .into_iter()
            .filter_map(|(field, value)| Some((Ship3::index_of(field)?, value)))
            .map(|(field, value)| DeltasMessage::set::<Ship3>(ship, field, &value));
        let current = [
            ("shield_front", gauges.shield_front.0),
            ("shield_back", gauges.shield_back.0),
        ];
        let current = current
            .into_iter()
            .filter_map(|(field, value)| Some((Ship6::index_of(field)?, value)))
            .map(|(field, value)| DeltasMessage::set::<Ship6>(ship, field, &value));
        let messages: Vec<GameMessage> = shared
            .chain(current)
            .map(|delta| delta.to_message())
            .collect();
        for &recipient in recipients {
            let addr = self.client_of(recipient);
            let Some((visit, session)) = addr.and_then(|addr| self.visiting(addr)) else {
                continue;
            };
            // Whoever does not have the ship yet gets its gauges along with it.
            let is_own = visit.helm.as_ref().is_some_and(|helm| helm.oid == ship);
            let is_there =
                is_own || shown.entity_id != 0 || visit.ships.contains_key(&shown.visit_id);
            if is_there {
                for message in &messages {
                    session.send(message);
                }
            }
        }
        names
    }
}

#[cfg(test)]
mod tests {
    use sg_adapter_common::client::AdapterClientConfig;
    use sg_adapter_common::entry::EntryMode;
    use sg_adapter_common::installed::InstalledFiles;
    use sg_gateway::{GatewayConfig, GatewayServer, SpaceGatewayHandler};
    use sg_modules::{
        SpaceRequirements, ASSETS_CLASSIC_BASE_V1, SYS_FLIGHT_V1, SYS_SCENE_V1, SYS_WORLD_V1,
    };
    use sg_proto::{DisplayAttribute, SceneEntityShown, VisitorJoined};
    use sg_space::scene::{build, check_installed_world, fixture, installed_world_pack};
    use sg_space::{
        PackContents, SpaceConfig, SpaceManager, StubTokenIssuer, VisitTokenClaims,
        VisitTokenVerifier, DEFAULT_SPATIAL_CHAT_RANGE,
    };

    use super::*;
    use crate::dialect::Restoration;
    use crate::link::EntryAdmission;
    use crate::test_client::{ClientLogin, RestorationTestClient};
    use crate::wire::MAX_SHIP_ID;

    const SECTOR: &str = "sector";
    const WORLD: &str = "space_test_sector";
    /// The visit of a pilot from another galaxy, whom only the test tells of.
    const STRANGER: u64 = 1 << 40;

    /// An adapter that does only what the test has it do, in a Shared Space for ships.
    struct Hangar {
        server: Server<Restoration>,
        events: mpsc::UnboundedReceiver<EdgeEvent>,
        _core: GatewayServer,
    }

    impl Hangar {
        async fn open() -> Self {
            let files = fixture::sector_files();
            let mut description = fixture::sector();
            // Clients only know ships of the content that every galaxy has.
            description.pack = Some(ASSETS_CLASSIC_BASE_V1.into());
            description.world.pack = None;
            let sector = build(&description, &files).unwrap();
            let requires = sector.requires.iter().map(|id| id.as_str());
            let requirements = SpaceRequirements::new(requires, sector.asset_packs);
            let issuer = StubTokenIssuer::from_seed([9; 32]);
            let mut manager = SpaceManager::new(VisitTokenVerifier::new([issuer.verifying_key()]));
            // These stand for what comes with every client.
            let contents = PackContents {
                files: templates().collect(),
                ..PackContents::default()
            };
            manager.register_pack(ASSETS_CLASSIC_BASE_V1, contents);
            manager
                .host(SpaceConfig {
                    space_id: SECTOR.into(),
                    scene_id: sector.scene_id,
                    scene: sector.scene,
                    max_visitors: 16,
                    spatial_chat_range: DEFAULT_SPATIAL_CHAT_RANGE,
                    requirements,
                    moderators: Default::default(),
                })
                .unwrap();
            let handler = SpaceGatewayHandler::unauthenticated_for_tests(manager);
            let core = GatewayServer::bind("127.0.0.1:0", GatewayConfig::new(handler));
            let core = core.await.unwrap();

            let hash = check_installed_world(&files, WORLD).unwrap();
            let installed = InstalledFiles {
                worlds: [(installed_world_pack(WORLD).to_string(), hash)].into(),
                templates: templates().collect(),
            };
            let url = format!("ws://{}", core.local_addr());
            let shared_core = AdapterClientConfig::new(url, "resto", "test", "any")
                .with_handler(SYS_SCENE_V1)
                .with_handler(SYS_WORLD_V1)
                .with_handler(SYS_FLIGHT_V1)
                .with_installed(installed);
            let config = EdgeConfig::classic("127.0.0.1:0".parse().unwrap(), shared_core, SECTOR);
            let catalog = config.presenter.catalog();
            let link = SharedCoreLink::connect(config.shared_core.clone(), catalog);
            let link = link.await.unwrap();
            let socket = UdpSocket::bind(config.bind_addr).await.unwrap();
            let (sender, events) = mpsc::unbounded_channel();
            let (notifications, _) = broadcast::channel(16);
            Self {
                server: Server::new(config, socket, link, sender, notifications),
                events,
                _core: core,
            }
        }

        async fn login(&mut self, character: &str) -> ClientLogin {
            let now = unix_time();
            let token = StubTokenIssuer::from_seed([9; 32]).issue(&VisitTokenClaims {
                origin_galaxy_id: "resto".into(),
                canonical_character_id: character.into(),
                space_id: SECTOR.into(),
                issued_at_unix: now,
                expires_at_unix: now + 300,
                ..Default::default()
            });
            let admission = EntryAdmission {
                canonical_character_id: character.into(),
                home_oid: 1,
                space_id: SECTOR.into(),
                visit_token: token,
                shell: CharacterShell {
                    canonical_character_id: character.into(),
                    origin_galaxy_id: "resto".into(),
                    display_name: character.into(),
                    scale: 1.0,
                    ..Default::default()
                },
                mode: EntryMode::CharacterSelect,
                in_world: None,
                client: None,
                ship: None,
            };
            let secret = character.as_bytes().to_vec();
            let authorized = self.server.authorize(secret.clone(), &admission).await;
            authorized.unwrap();
            let addr = self.server.socket.local_addr().unwrap();
            let login = ClientLogin::new(addr, secret, 1);
            templates().fold(login, |login, template| login.with_template(&template))
        }

        /// Lets a character fly in with a client of its own.
        async fn arrive(&mut self, character: &str) -> (RestorationTestClient, u64) {
            let login = self.login(character).await;
            let entering = tokio::spawn(RestorationTestClient::enter(login));
            self.run_until("the client is in", |_| entering.is_finished())
                .await;
            let visit_id = self.server.link.visit_of(character).unwrap();
            (entering.await.unwrap(), visit_id)
        }

        /// Runs the adapter as [`Server::run`] does.
        async fn run_until(
            &mut self,
            what: &str,
            condition: impl Fn(&Server<Restoration>) -> bool,
        ) {
            let deadline = Instant::now() + Duration::from_secs(5);
            let mut buffer = vec![0; 2048];
            while !condition(&self.server) {
                assert!(Instant::now() < deadline, "waited in vain until {what}");
                let server = &mut self.server;
                tokio::select! {
                    received = server.socket.recv_from(&mut buffer) => {
                        let (len, from) = received.unwrap();
                        server.datagram(from, &buffer[..len]).await;
                    }
                    event = server.link.next_event() => server.link_event(event).await,
                    () = tokio::time::sleep(Duration::from_millis(5)) => server.tick(),
                }
                self.server.flush().await;
            }
        }

        /// Has the Shared Core tell `recipient` that someone else joined, and flies.
        fn meet_stranger(&mut self, recipient: u64) {
            let joined = VisitorJoined {
                space_id: SECTOR.into(),
                visitor: Some(Visitor {
                    visit_id: STRANGER,
                    character_shell: Some(CharacterShell {
                        canonical_character_id: "stranger".into(),
                        display_name: "Stranger".into(),
                        scale: 1.0,
                        ..Default::default()
                    }),
                    transform: Some(Transform::default()),
                    ..Default::default()
                }),
            };
            self.server.frame(STRANGER, joined.into());
            self.fly_stranger(recipient, None);
        }

        fn fly_stranger(&mut self, recipient: u64, ship: Option<ShipLook>) {
            let state = FlightFrame::FlightState(FlightState {
                recipient_visit_ids: vec![recipient],
                visit_id: STRANGER,
                pose: Some(FlightPose::at_rest(Vector3::ZERO, Rotation::NONE)),
                ship,
                jumped: true,
            });
            self.server.frame(STRANGER, state.into());
        }

        fn show_hull(&mut self, recipient: u64, visit_id: u64, entity_id: u64, hull: f32) {
            let attribute = |name: &str, current, maximum| DisplayAttribute {
                name: name.into(),
                current,
                maximum,
                ..Default::default()
            };
            let shown = DisplayFrame::AttributesShown(AttributesShown {
                recipient_visit_ids: vec![recipient],
                visit_id,
                entity_id,
                attributes: vec![
                    attribute("hull", hull, 300.0),
                    attribute("shield_front", 7.0, 80.0),
                ],
            });
            self.server.frame(visit_id, shown.into());
        }

        fn show_ship(&mut self, recipient: u64, entity_id: u64, name: String) {
            self.show_object(recipient, entity_id, name, fixture::XWING);
        }

        fn show_object(&mut self, recipient: u64, entity_id: u64, name: String, template: &str) {
            self.show_object_at(recipient, entity_id, name, template, Transform::default());
        }

        fn show_object_at(
            &mut self,
            recipient: u64,
            entity_id: u64,
            name: String,
            template: &str,
            at: Transform,
        ) {
            let shown = SceneFrame::Shown(SceneEntityShown {
                recipient_visit_ids: vec![recipient],
                entity: Some(SceneEntity {
                    entity_id,
                    template_path: template.into(),
                    asset_pack_id: ASSETS_CLASSIC_BASE_V1.into(),
                    name,
                    transform: Some(at),
                    ..Default::default()
                }),
            });
            self.server.frame(0, shown.into());
        }

        /// How many ships have a number, and how many have gauges.
        fn kept(&self) -> (usize, usize) {
            (self.server.ship_ids.len(), self.server.gauges.len())
        }
    }

    fn templates() -> impl Iterator<Item = String> {
        let files = fixture::sector_files().into_keys();
        files.filter(|path| path.ends_with(".iff"))
    }

    #[tokio::test]
    async fn a_ship_appears_with_the_gauges_that_were_told_before_it() {
        let mut hangar = Hangar::open().await;
        let (han, visit) = hangar.arrive("han").await;
        // All of this comes before the client has room for the stranger.
        hangar.meet_stranger(visit);
        hangar.show_hull(visit, STRANGER, 0, 120.0);
        let Some(Client {
            stage: Stage::Visiting(visiting),
            ..
        }) = hangar.server.clients.values().next()
        else {
            panic!("Han is visiting");
        };
        assert!(visiting.awaited.contains_key(&STRANGER));
        hangar
            .run_until("the stranger's ship is there", |_| {
                han.world().others_ship("Stranger").is_some()
            })
            .await;
        let gauges = |name: &str| {
            let world = han.world();
            let (_, ship) = world.others_ship(name)?;
            Some((ship.gauges.hull, ship.gauges.shield_front))
        };
        assert_eq!(gauges("Stranger"), Some(((120.0, 300.0), (7.0, 80.0))));

        // The same if the client is about to be told of another ship.
        let ship = ShipLook {
            name: "Ghost".into(),
            ..Ship::default().look
        };
        hangar.fly_stranger(visit, Some(ship));
        hangar.show_hull(visit, STRANGER, 0, 60.0);
        hangar
            .run_until("the stranger has another ship", |_| {
                let world = han.world();
                let ship = world.others_ship("Stranger");
                ship.is_some_and(|(_, ship)| ship.name == "Ghost")
            })
            .await;
        assert_eq!(gauges("Stranger"), Some(((60.0, 300.0), (7.0, 80.0))));
        assert_eq!(han.world().faults, [""; 0]);
        assert_eq!(han.world().system_messages, [""; 0]);
    }

    #[tokio::test]
    async fn objects_that_are_replaced_or_gone_keep_no_number_and_no_gauges() {
        let mut hangar = Hangar::open().await;
        let (han, visit) = hangar.arrive("han").await;
        let before = hangar.kept();
        for change in 0..20 {
            hangar.show_ship(visit, 900, format!("Turret {change}"));
            hangar.show_hull(visit, 0, 900, 10.0);
            assert_eq!(hangar.kept(), (before.0 + 1, before.1 + 1));
        }
        // The Shared Core does not know the turret, which someone who arrives finds out.
        let (luke, _) = hangar.arrive("luke").await;
        let pilots = 1;
        assert_eq!(hangar.kept(), (before.0 + pilots, before.1));
        hangar
            .run_until("the turret is gone", |_| {
                let world = han.world();
                (0..20).all(|change| world.thing(&format!("Turret {change}")).is_none())
            })
            .await;
        assert_eq!(han.world().faults, [""; 0]);
        assert_eq!(luke.world().faults, [""; 0]);
    }

    #[tokio::test]
    async fn a_ship_stays_for_others_when_it_is_told_of_without_its_template() {
        let mut hangar = Hangar::open().await;
        let (han, visit) = hangar.arrive("han").await;
        let (luke, other) = hangar.arrive("luke").await;
        let there = |client: &RestorationTestClient, name: &str| {
            client.world().thing(name).map(|(oid, _)| oid)
        };
        hangar.show_ship(visit, 900, "Turret".into());
        hangar
            .run_until("Han sees the turret", |_| there(&han, "Turret").is_some())
            .await;
        let turret = there(&han, "Turret");
        assert_eq!(there(&luke, "Turret"), None);
        let kept = hangar.kept();

        // Luke's client lacks it, now and after it has moved.
        hangar.show_object(other, 900, "Turret".into(), "");
        let to = Transform {
            x: 40.0,
            ..Default::default()
        };
        let moved = SceneFrame::Moved(SceneEntityMoved {
            recipient_visit_ids: vec![visit, other],
            entity_id: 900,
            transform: Some(to),
            ..Default::default()
        });
        hangar.server.frame(0, moved.into());
        hangar.show_ship(visit, 901, "Tug".into());
        hangar.show_ship(other, 901, "Tug".into());
        hangar
            .run_until("both see the tug", |_| {
                there(&han, "Tug").is_some() && there(&luke, "Tug").is_some()
            })
            .await;
        assert_eq!(there(&han, "Tug"), there(&luke, "Tug"));
        assert_eq!(there(&han, "Turret"), turret);
        assert_eq!(there(&luke, "Turret"), None);
        assert_eq!(hangar.kept().0, kept.0 + 1);

        // Then Luke's client gets it, and has the same one.
        hangar.show_object_at(other, 900, "Turret".into(), fixture::XWING, to);
        hangar
            .run_until("Luke sees the turret", |_| there(&luke, "Turret").is_some())
            .await;
        assert_eq!(there(&luke, "Turret"), turret);
        assert_eq!(there(&han, "Turret"), turret);
        for client in [&han, &luke] {
            assert_eq!(client.world().faults, [""; 0]);
        }
    }

    /// The object is kept for all clients together, but only those that have it hear what becomes of it.
    #[tokio::test]
    async fn a_client_that_is_denied_an_object_hears_nothing_of_its_attributes() {
        let mut hangar = Hangar::open().await;
        let (han, visit) = hangar.arrive("han").await;
        let (luke, other) = hangar.arrive("luke").await;
        hangar.show_ship(visit, 900, "Turret".into());
        hangar.show_object(other, 900, "Turret".into(), "");
        let show = |hangar: &mut Hangar, name: &str, current: f32| {
            let shown = DisplayFrame::AttributesShown(AttributesShown {
                recipient_visit_ids: vec![visit, other],
                entity_id: 900,
                attributes: vec![DisplayAttribute {
                    name: name.into(),
                    current,
                    maximum: 300.0,
                    ..Default::default()
                }],
                ..Default::default()
            });
            hangar.server.frame(0, shown.into());
        };
        let hull = |client: &RestorationTestClient| {
            let world = client.world();
            world.thing("Turret").map(|(_, ship)| ship.gauges.hull)
        };
        show(&mut hangar, "hull", 120.0);
        // No client has a gauge for this, so that it is told in words.
        show(&mut hangar, "heat", 30.0);
        // Whatever Luke was sent has arrived once this has.
        hangar.show_ship(other, 901, "Tug".into());
        hangar
            .run_until("Han has heard, and Luke sees the tug", |_| {
                hull(&han) == Some((120.0, 300.0))
                    && !han.world().system_messages.is_empty()
                    && luke.world().thing("Tug").is_some()
            })
            .await;
        assert_eq!(luke.world().system_messages, [""; 0]);
        assert_eq!(luke.world().faults, [""; 0]);

        // The gauges were kept, and come along once Luke's client has the ship.
        hangar.show_ship(other, 900, "Turret".into());
        hangar
            .run_until("Luke sees the turret", |_| {
                hull(&luke) == Some((120.0, 300.0))
            })
            .await;
        assert_eq!(luke.world().faults, [""; 0]);
    }

    /// Ships are in space only, also if the Shared Core shows one on the ground.
    #[tokio::test]
    async fn nobody_on_the_ground_hears_of_the_attributes_of_a_ship() {
        let mut hangar = Hangar::open().await;
        let (han, visit) = hangar.arrive("han").await;
        let scene = hangar.server.scenes.brought.get_mut(SECTOR).unwrap();
        scene.terrain = "terrain/tatooine.trn".into();
        hangar.show_ship(visit, 900, "Turret".into());
        hangar.show_object(visit, 901, "Crate".into(), fixture::BEACON);
        for (entity_id, is_there) in [(900, false), (901, true)] {
            let object = hangar.server.objects.get(SECTOR, entity_id).unwrap();
            assert_eq!(object.looks.is_some(), is_there);
            let shown = DisplayFrame::AttributesShown(AttributesShown {
                recipient_visit_ids: vec![visit],
                entity_id,
                attributes: vec![DisplayAttribute {
                    name: "heat".into(),
                    current: 30.0,
                    maximum: 300.0,
                    ..Default::default()
                }],
                ..Default::default()
            });
            hangar.server.frame(0, shown.into());
        }
        // Whatever Han was sent of the turret has arrived once this has.
        let heard = || han.world().system_messages.clone();
        hangar
            .run_until("Han hears of the crate", |_| {
                heard().iter().any(|text| text.starts_with("Crate"))
            })
            .await;
        assert_eq!(heard(), ["Crate heat: 30/300"]);
        assert_eq!(han.world().faults, [""; 0]);
    }

    #[tokio::test]
    async fn a_pilot_for_whose_ship_there_is_no_number_goes_home() {
        let mut hangar = Hangar::open().await;
        for oid in 1..=u64::from(MAX_SHIP_ID) {
            hangar.server.ship_ids.assign(oid).unwrap();
        }
        let login = hangar.login("han").await;
        let entering = tokio::spawn(RestorationTestClient::enter(login));
        hangar
            .run_until("Han is home", |server| server.characters.is_empty())
            .await;
        entering.abort();
        let Ok(EdgeEvent::Returned(action)) = hangar.events.try_recv() else {
            panic!("the visit never started");
        };
        let ExitReason::EntryRejected { reason } = &action.reason else {
            panic!("{action:?}");
        };
        assert!(reason.contains("too many ships"), "{reason}");
        assert_eq!(hangar.server.link.visit_of("han"), None);
        let mut clients = hangar.server.clients.values();
        assert!(clients.all(|client| !matches!(client.stage, Stage::Visiting(_))));
    }
}
