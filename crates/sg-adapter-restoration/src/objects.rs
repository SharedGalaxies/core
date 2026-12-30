//! The objects that Shared Spaces show with `sg.shared.capability.scene.v1`, as an adapter knows
//! them.

use std::collections::{BTreeMap, BTreeSet};

use sg_proto::{Rotation, SceneEntity, Transform};

use crate::oid;
use crate::presentation::PresentedObject;

/// An object in the scene of a Shared Space.
#[derive(Clone, Debug)]
pub(crate) struct SceneObject {
    /// Its local object id. No other object of the adapter ever has the same.
    pub oid: u64,
    pub entity: SceneEntity,
    /// How local clients show it. `None` while there is none that has its template.
    pub looks: Option<PresentedObject>,
    /// Counts the movements.
    pub moves: i32,
    /// The visits that the Shared Core shows it to without its template, as their clients lack that. It says
    /// so to each on its own, and the object is the same for all others.
    withheld_from: BTreeSet<u64>,
}

impl SceneObject {
    pub fn place(&self) -> Transform {
        self.entity.transform.unwrap_or_default()
    }

    /// How it is turned, which is more than its place says in the scenes that are made for flight.
    pub fn rotation(&self) -> Rotation {
        let turned = self.entity.orientation;
        turned.unwrap_or_else(|| Rotation::from_angles(self.place().yaw, 0.0, 0.0))
    }

    /// Whether a visit that is shown objects may see this one.
    pub fn is_for(&self, visit_id: u64) -> bool {
        !self.withheld_from.contains(&visit_id)
    }

    /// The entity as it is, going by what the Shared Core says of it to somebody. Without a template, that
    /// is all but how it looks.
    fn completed(&self, told: &SceneEntity) -> SceneEntity {
        let mut entity = told.clone();
        if is_withheld(told) {
            entity.template_path.clone_from(&self.entity.template_path);
            entity.asset_pack_id.clone_from(&self.entity.asset_pack_id);
        }
        entity
    }

    fn has_look_of(&self, entity: &SceneEntity) -> bool {
        self.entity.template_path == entity.template_path
            && self.entity.asset_pack_id == entity.asset_pack_id
    }

    fn withhold(&mut self, visits: &[u64], is_withheld: bool) {
        for visit_id in visits {
            match is_withheld {
                true => self.withheld_from.insert(*visit_id),
                false => self.withheld_from.remove(visit_id),
            };
        }
    }

    pub fn is_usable(&self) -> bool {
        !self.entity.use_label.is_empty()
    }
}

/// Whether the Shared Core keeps the look of an entity from whom it tells of it.
fn is_withheld(told: &SceneEntity) -> bool {
    told.template_path.is_empty()
}

/// The objects of every Shared Space where some local visitor is shown them, by the id that the space
/// gave them.
///
/// The Shared Core tells of changes only those who are shown objects. So what is known of a space holds
/// for as long as one of them is there or on the way, whoever else is.
#[derive(Debug, Default)]
pub(crate) struct SceneObjects {
    last: u64,
    spaces: BTreeMap<String, BTreeMap<u64, SceneObject>>,
    /// The visits that the Shared Core shows objects to, and where each is. It shows none to a visit
    /// without `sg.shared.capability.scene.v1`, whatever others in the same Shared Space see.
    onlookers: BTreeMap<u64, String>,
}

/// How an object differs from what the adapter knew.
#[derive(Debug)]
pub(crate) enum SceneChange {
    Gone(SceneObject),
    /// The object with this id is somewhere else.
    Moved(u64),
    /// There is a new object with this id.
    Shown(u64),
}

/// What comes of it that the Shared Core shows an object to some visits.
#[derive(Debug)]
pub(crate) enum Showing {
    /// It is new, or takes the place of another one.
    New(Option<SceneObject>),
    /// It is the one that is known. These visits see it from now on, or no longer.
    Known(Vec<u64>),
}

impl SceneObjects {
    /// Learns what is in a Shared Space as a visitor enters, and returns what is new about it for
    /// others who are there. The Shared Core may have dropped them, and then they got no news.
    ///
    /// `entities` are all there are if the visitor `is_shown` objects, even if that is none, and say
    /// nothing otherwise. One without a template is withheld from this visitor alone.
    #[must_use]
    pub fn enter(
        &mut self,
        visit_id: u64,
        space_id: &str,
        is_shown: bool,
        entities: &[SceneEntity],
        looks: impl Fn(&SceneEntity) -> Option<PresentedObject>,
    ) -> Vec<SceneChange> {
        if !is_shown {
            return Vec::new();
        }
        self.shown_to(space_id, &[visit_id]);
        let known = self.spaces.entry(space_id.to_owned()).or_default();
        let present: BTreeSet<u64> = entities.iter().map(|entity| entity.entity_id).collect();
        let gone: Vec<u64> = known.keys().copied().collect();
        let gone = gone.into_iter().filter(|id| !present.contains(id));
        let mut changes: Vec<_> = gone
            .filter_map(|id| known.remove(&id).map(SceneChange::Gone))
            .collect();
        for told in entities {
            let id = told.entity_id;
            let object = self.get_mut(space_id, id);
            let entity = &match object {
                Some(object) => {
                    object.withhold(&[visit_id], is_withheld(told));
                    object.completed(told)
                }
                None => told.clone(),
            };
            let known = self.get(space_id, id).map(|object| &object.entity);
            let elsewhere = known.map(|known| SceneEntity {
                transform: entity.transform,
                orientation: entity.orientation,
                ..known.clone()
            });
            if known == Some(entity) {
                continue;
            }
            if elsewhere.as_ref() == Some(entity) {
                let place = entity.transform.unwrap_or_default();
                self.move_to(space_id, id, place, entity.orientation);
                changes.push(SceneChange::Moved(id));
                continue;
            }
            let replaced = self.put(space_id, entity.clone(), looks(entity));
            if let Some(object) = self.get_mut(space_id, id) {
                object.withhold(&[visit_id], is_withheld(told));
            }
            changes.extend(replaced.map(SceneChange::Gone));
            changes.push(SceneChange::Shown(id));
        }
        changes
    }

    /// Whether a visit has the objects around it on the screen, other than those that are withheld from it.
    pub fn are_shown_to(&self, visit_id: u64) -> bool {
        self.onlookers.contains_key(&visit_id)
    }

    /// Whether a visit in the same Shared Space is shown an object.
    pub fn sees(&self, visit_id: u64, object: &SceneObject) -> bool {
        self.are_shown_to(visit_id) && object.is_for(visit_id)
    }

    /// Notes to whom the Shared Core shows the objects of a Shared Space.
    pub fn shown_to(&mut self, space_id: &str, visits: &[u64]) {
        let visits = visits.iter().map(|id| (*id, space_id.to_owned()));
        self.onlookers.extend(visits);
    }

    /// Learns what the Shared Core shows to `visits`. Clients that have different files are each told on
    /// their own, one after the other, and only the first news of a change make for a new object.
    #[must_use]
    pub fn show(
        &mut self,
        space_id: &str,
        visits: &[u64],
        told: &SceneEntity,
        looks: impl FnOnce(&SceneEntity) -> Option<PresentedObject>,
    ) -> Showing {
        let id = told.entity_id;
        let known = self.get(space_id, id);
        let sees = |object: &SceneObject, visit_id| self.sees(visit_id, object);
        let saw: Vec<bool> = visits
            .iter()
            .map(|visit_id| known.is_some_and(|object| sees(object, *visit_id)))
            .collect();
        let entity = known.map_or_else(|| told.clone(), |object| object.completed(told));
        let is_same = known.is_some_and(|object| object.entity == entity);
        let has_new_look = !known.is_some_and(|object| object.has_look_of(&entity));
        self.shown_to(space_id, visits);

        let mut replaced = None;
        if !is_same {
            let looks = looks(&entity);
            replaced = self.put(space_id, entity, looks);
        }
        // Nobody else has this look before the Shared Core says so to them as well.
        let onlookers = self.onlookers.iter();
        let others = onlookers.filter(|(id, at)| *at == space_id && !visits.contains(id));
        let others: Vec<u64> = others.map(|(id, _)| *id).collect();
        if let Some(object) = self.get_mut(space_id, id) {
            if has_new_look {
                object.withhold(&others, true);
            }
            object.withhold(visits, is_withheld(told));
        }
        if !is_same {
            return Showing::New(replaced);
        }
        let object = self.get(space_id, id);
        let changed = visits.iter().zip(saw).filter(|(visit_id, saw)| {
            object.is_some_and(|object| self.sees(**visit_id, object) != *saw)
        });
        Showing::Known(changed.map(|(visit_id, _)| *visit_id).collect())
    }

    /// Adds an object, and returns the one that it replaces, which was for the same visits.
    fn put(
        &mut self,
        space_id: &str,
        entity: SceneEntity,
        looks: Option<PresentedObject>,
    ) -> Option<SceneObject> {
        self.last += 1;
        let objects = self.spaces.entry(space_id.to_owned()).or_default();
        let replaced = objects.remove(&entity.entity_id);
        let withheld_from = replaced.as_ref().map(|old| old.withheld_from.clone());
        let object = SceneObject {
            oid: oid::entity(self.last),
            entity,
            looks,
            moves: 0,
            withheld_from: withheld_from.unwrap_or_default(),
        };
        objects.insert(object.entity.entity_id, object);
        replaced
    }

    pub fn move_to(
        &mut self,
        space_id: &str,
        id: u64,
        to: Transform,
        orientation: Option<Rotation>,
    ) -> Option<&SceneObject> {
        let object = self.spaces.get_mut(space_id)?.get_mut(&id)?;
        object.entity.transform = Some(to);
        object.entity.orientation = orientation;
        object.moves = object.moves.wrapping_add(1);
        Some(object)
    }

    pub fn remove(&mut self, space_id: &str, id: u64) -> Option<SceneObject> {
        self.spaces.get_mut(space_id)?.remove(&id)
    }

    pub fn get(&self, space_id: &str, id: u64) -> Option<&SceneObject> {
        self.spaces.get(space_id)?.get(&id)
    }

    pub fn get_mut(&mut self, space_id: &str, id: u64) -> Option<&mut SceneObject> {
        self.spaces.get_mut(space_id)?.get_mut(&id)
    }

    /// The object of a Shared Space with a local object id, if it is shown to a visit there.
    pub fn at(&self, visit_id: u64, space_id: &str, oid: u64) -> Option<&SceneObject> {
        let mut shown = self.seen_by(visit_id, space_id);
        shown.find(|object| object.oid == oid)
    }

    /// Whether there still is an object with a local object id in any Shared Space.
    pub fn has(&self, oid: u64) -> bool {
        let mut objects = self.spaces.values().flat_map(|objects| objects.values());
        objects.any(|object| object.oid == oid)
    }

    pub fn of_space(&self, space_id: &str) -> impl Iterator<Item = &SceneObject> {
        self.spaces
            .get(space_id)
            .into_iter()
            .flat_map(|o| o.values())
    }

    /// The objects of a Shared Space as far as they are shown to a visit there.
    pub fn seen_by(&self, visit_id: u64, space_id: &str) -> impl Iterator<Item = &SceneObject> {
        let objects = self.of_space(space_id);
        objects.filter(move |object| self.sees(visit_id, object))
    }

    /// Forgets the visits that are over. Returns the objects of the Shared Spaces where nobody is left
    /// who is shown them, which are forgotten as well.
    pub fn retain_visits(&mut self, goes_on: impl Fn(u64) -> bool) -> Vec<SceneObject> {
        self.onlookers.retain(|visit_id, _| goes_on(*visit_id));
        let watched: BTreeSet<&String> = self.onlookers.values().collect();
        let mut forgotten = Vec::new();
        self.spaces.retain(|space_id, objects| {
            let is_watched = watched.contains(space_id);
            if !is_watched {
                forgotten.extend(std::mem::take(objects).into_values());
            }
            for object in objects.values_mut() {
                object.withheld_from.retain(|visit_id| goes_on(*visit_id));
            }
            is_watched
        });
        forgotten
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entity(entity_id: u64, name: &str, x: f32) -> SceneEntity {
        SceneEntity {
            entity_id,
            template_path: "thing.iff".into(),
            name: name.into(),
            transform: Some(Transform {
                x,
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    #[test]
    fn a_newcomers_snapshot_corrects_what_others_missed() {
        let mut objects = SceneObjects::default();
        let known = [
            entity(1, "gone", 1.0),
            entity(2, "same", 1.0),
            entity(3, "moved", 1.0),
            entity(4, "renamed", 1.0),
        ];
        let first = objects.enter(1, "cantina", true, &known, |_| None);
        assert!(first
            .iter()
            .all(|change| matches!(change, SceneChange::Shown(_))));
        assert_eq!(first.len(), known.len());
        let oids = |objects: &SceneObjects| -> BTreeMap<u64, u64> {
            let objects = objects.of_space("cantina");
            objects.map(|o| (o.entity.entity_id, o.oid)).collect()
        };
        let before = oids(&objects);

        let now = [
            known[1].clone(),
            entity(3, "moved", 2.0),
            entity(4, "with a new name", 1.0),
            entity(5, "new", 1.0),
        ];
        let changes = objects.enter(2, "cantina", true, &now, |_| None);
        let changes = changes.iter().map(|change| match change {
            SceneChange::Gone(object) => ("gone", object.entity.entity_id),
            SceneChange::Moved(id) => ("moved", *id),
            SceneChange::Shown(id) => ("shown", *id),
        });
        assert_eq!(
            changes.collect::<Vec<_>>(),
            [
                ("gone", 1),
                ("moved", 3),
                ("gone", 4),
                ("shown", 4),
                ("shown", 5)
            ]
        );
        let known: Vec<_> = objects.of_space("cantina").map(|o| &o.entity).collect();
        assert_eq!(known, now.iter().collect::<Vec<_>>());
        let after = oids(&objects);
        assert_eq!((after[&2], after[&3]), (before[&2], before[&3]));
        assert_ne!(after[&4], before[&4]);
        let again = objects.enter(3, "cantina", true, &now, |_| None);
        assert!(again.is_empty());

        // Someone who is shown objects and finds none knows that there are none.
        let gone = objects.enter(4, "cantina", true, &[], |_| None);
        assert_eq!(gone.len(), now.len());
        assert!(gone.iter().all(|c| matches!(c, SceneChange::Gone(_))));
        assert_eq!(objects.of_space("cantina").count(), 0);
        assert!(objects.are_shown_to(4));
    }

    fn lamp(template_path: &str) -> SceneEntity {
        SceneEntity {
            template_path: template_path.into(),
            asset_pack_id: "sg.shared.assets.festival.v1".into(),
            ..entity(1, "lamp", 1.0)
        }
    }

    #[test]
    fn an_object_stays_for_others_when_a_newcomer_lacks_its_template() {
        let mut objects = SceneObjects::default();
        let _ = objects.enter(1, "cantina", true, &[lamp("lamp.iff")], |_| None);
        let oid = objects.get("cantina", 1).unwrap().oid;
        assert!(objects
            .enter(2, "cantina", true, &[lamp("")], |_| None)
            .is_empty());
        assert_eq!(
            objects.get("cantina", 1).unwrap().entity,
            lamp("lamp.iff"),
            "what is known of it"
        );
        assert!(objects.at(1, "cantina", oid).is_some());
        assert!(objects.at(2, "cantina", oid).is_none());

        // It is told of a new name without the template as well.
        let named = |template: &str| SceneEntity {
            name: "a lantern".into(),
            ..lamp(template)
        };
        let _ = objects.enter(3, "cantina", true, &[named("")], |_| None);
        let object = objects.get("cantina", 1).unwrap();
        assert_eq!(object.entity, named("lamp.iff"));
        assert_ne!(object.oid, oid);
        let sees = |objects: &SceneObjects| {
            [1, 2, 3].map(|visit_id| objects.seen_by(visit_id, "cantina").count())
        };
        assert_eq!(sees(&objects), [1, 0, 0]);

        // One of them gets the pack, and has the same object as the others then.
        let oid = object.oid;
        let shown = objects.show("cantina", &[2], &named("lamp.iff"), |_| None);
        assert!(matches!(shown, Showing::Known(changed) if changed == [2]));
        assert_eq!(objects.get("cantina", 1).unwrap().oid, oid);
        assert_eq!(sees(&objects), [1, 1, 0]);
    }

    #[test]
    fn an_object_that_nobody_could_see_is_there_for_the_first_who_can() {
        let mut objects = SceneObjects::default();
        let _ = objects.enter(1, "cantina", true, &[lamp("")], |_| None);
        assert_eq!(objects.seen_by(1, "cantina").count(), 0);
        let changes = objects.enter(2, "cantina", true, &[lamp("lamp.iff")], |_| None);
        assert!(matches!(
            changes[..],
            [SceneChange::Gone(_), SceneChange::Shown(1)]
        ));
        assert_eq!(objects.seen_by(1, "cantina").count(), 0);
        assert_eq!(objects.seen_by(2, "cantina").count(), 1);
    }

    #[test]
    fn a_change_that_each_kind_of_client_is_told_of_happens_once_in_any_order() {
        for order in [["new.iff", ""], ["", "new.iff"]] {
            let mut objects = SceneObjects::default();
            for visit_id in [1, 2] {
                let _ = objects.enter(visit_id, "cantina", true, &[lamp("old.iff")], |_| None);
            }
            // Visit 1 has the new template, and visit 2 lacks it.
            let mut new = 0;
            for template in order {
                let visit_id = if template.is_empty() { 2 } else { 1 };
                let shown = objects.show("cantina", &[visit_id], &lamp(template), |_| None);
                new += usize::from(matches!(shown, Showing::New(_)));
                // At no time is visit 2 shown what it lacks.
                let mut seen = objects.seen_by(2, "cantina");
                assert!(seen.all(|object| object.entity.template_path != "new.iff"));
            }
            assert_eq!(new, 1, "{order:?}");
            assert_eq!(objects.seen_by(1, "cantina").count(), 1);
            assert_eq!(objects.seen_by(2, "cantina").count(), 0);
        }
    }

    #[test]
    fn whoever_is_shown_no_object_takes_none_from_others() {
        let mut objects = SceneObjects::default();
        let lamp = [entity(1, "lamp", 1.0)];
        let shown = objects.enter(1, "cantina", true, &lamp, |_| None);
        assert_eq!(shown.len(), 1);
        let nothing = objects.enter(2, "cantina", false, &[], |_| None);
        assert!(nothing.is_empty());
        let oid = objects.get("cantina", 1).unwrap().oid;
        assert!(objects.at(1, "cantina", oid).is_some());
        assert!(objects.at(2, "cantina", oid).is_none());
        assert_eq!(objects.seen_by(1, "cantina").count(), 1);
        assert_eq!(objects.seen_by(2, "cantina").count(), 0);

        // Whoever is told of an object is shown objects, whatever was known at first.
        objects.shown_to("cantina", &[1, 3]);
        assert!(objects.are_shown_to(3) && !objects.are_shown_to(2));
        assert!(objects.retain_visits(|visit_id| visit_id == 1).is_empty());
        assert!(objects.are_shown_to(1) && !objects.are_shown_to(3));
    }

    #[test]
    fn objects_are_forgotten_with_the_last_who_is_shown_them_whoever_else_stays() {
        let mut objects = SceneObjects::default();
        let lamp = [entity(1, "lamp", 1.0)];
        let _ = objects.enter(1, "cantina", true, &lamp, |_| None);
        let _ = objects.enter(2, "cantina", false, &[], |_| None);
        let _ = objects.enter(3, "lounge", true, &lamp, |_| None);
        let oid = objects.get("cantina", 1).unwrap().oid;
        // Someone still on the way hears of changes just as well.
        let _ = objects.enter(4, "cantina", true, &lamp, |_| None);
        assert!(objects.retain_visits(|visit_id| visit_id != 1).is_empty());
        assert!(objects.has(oid));

        let gone = objects.retain_visits(|visit_id| [2, 3].contains(&visit_id));
        assert_eq!(gone.iter().map(|o| o.oid).collect::<Vec<_>>(), [oid]);
        assert!(!objects.has(oid));
        assert_eq!(objects.of_space("lounge").count(), 1);

        // The Shared Core removes the lamp, and tells nobody here. The next one is not shown it.
        let nothing = objects.enter(5, "cantina", true, &[], |_| None);
        assert!(nothing.is_empty());
        objects.shown_to("cantina", &[5]);
        let chair = entity(2, "chair", 2.0);
        assert!(matches!(
            objects.show("cantina", &[5], &chair, |_| None),
            Showing::New(None)
        ));
        let seen = objects.seen_by(5, "cantina").map(|o| o.entity.entity_id);
        assert_eq!(seen.collect::<Vec<_>>(), [2]);
        assert!(objects.at(5, "cantina", oid).is_none());
    }
}
