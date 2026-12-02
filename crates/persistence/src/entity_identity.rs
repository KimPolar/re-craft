//! Validate UUIDs in observed entity records without authorizing a save.

use std::collections::BTreeMap;

use anyhow::{Context, Result, bail, ensure};

use crate::nbt::{self, NamedTag, Tag, TagType};

/// Identities from records the caller actually observed. A snapshot may be
/// merged as equivalent only when the caller knows it is another view of the
/// same entities. Uncaptured and live entities still need separate checks.
#[derive(Default)]
pub struct EntityIdentityIndex<'a> {
    records: BTreeMap<[i32; 4], Option<&'a Tag>>,
}

impl<'a> EntityIdentityIndex<'a> {
    /// Add independent records, rejecting any existing UUID. Failure leaves
    /// the index unchanged, including when a nested passenger is invalid.
    pub fn add_disjoint(&mut self, records: &'a [Tag]) -> Result<()> {
        self.add_records(records, false)
    }

    /// Merge another view of the same records. Repeated UUIDs must have the
    /// exact same NBT representation; duplicates inside this view are rejected.
    pub fn merge_equivalent_snapshot(&mut self, records: &'a [Tag]) -> Result<()> {
        self.add_records(records, true)
    }

    /// Reserve an independently observed UUID whose complete NBT is absent.
    pub fn reserve(&mut self, uuid: [i32; 4]) -> Result<()> {
        ensure!(
            !self.records.contains_key(&uuid),
            "entity UUID conflicts with an earlier observation"
        );
        self.records.insert(uuid, None);
        Ok(())
    }

    pub fn ids(&self) -> impl Iterator<Item = [i32; 4]> + '_ {
        self.records.keys().copied()
    }

    fn add_records(&mut self, records: &'a [Tag], equivalent: bool) -> Result<()> {
        let mut pending: Vec<_> = records.iter().collect();
        let mut added = BTreeMap::new();
        while let Some(record) = pending.pop() {
            let Tag::Compound(fields) = record else {
                bail!("entity record is not a compound")
            };
            let mut uuids = fields.iter().filter(|(name, _)| name.matches("UUID"));
            let Some((_, Tag::IntArray(words))) = uuids.next() else {
                bail!("entity UUID is missing or invalid")
            };
            ensure!(uuids.next().is_none(), "entity UUID is duplicated");
            let uuid: [i32; 4] = words.as_slice().try_into().context("invalid entity UUID")?;
            ensure!(
                added.insert(uuid, record).is_none(),
                "duplicate entity UUID within one snapshot"
            );
            if let Some(previous) = self.records.get(&uuid) {
                ensure!(
                    equivalent,
                    "entity UUID conflicts with an earlier observation"
                );
                let previous = previous.context("entity UUID has no record to compare")?;
                ensure!(
                    same_record(previous, record)?,
                    "entity UUID has different records"
                );
            }
            let mut passengers = fields.iter().filter(|(name, _)| name.matches("Passengers"));
            if let Some((_, value)) = passengers.next() {
                let Tag::List {
                    element_type,
                    values,
                } = value
                else {
                    bail!("entity passengers are not a list")
                };
                ensure!(
                    *element_type == TagType::Compound
                        || (*element_type == TagType::End && values.is_empty()),
                    "entity passengers have an invalid type"
                );
                pending.extend(values.iter());
            }
            ensure!(
                passengers.next().is_none(),
                "entity passengers are duplicated"
            );
        }
        for (uuid, record) in added {
            self.records.entry(uuid).or_insert(Some(record));
        }
        Ok(())
    }
}

fn same_record(left: &Tag, right: &Tag) -> Result<bool> {
    if std::ptr::eq(left, right) {
        return Ok(true);
    }
    let encode = |value: &Tag| {
        nbt::write(&NamedTag {
            name: "".into(),
            value: value.clone(),
        })
    };
    Ok(encode(left)? == encode(right)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    fn entity(uuid: [i32; 4], passengers: Vec<Tag>, marker: f64) -> Tag {
        Tag::Compound(vec![
            ("UUID".into(), Tag::IntArray(uuid.to_vec())),
            ("marker".into(), Tag::Double(marker)),
            (
                "Passengers".into(),
                Tag::List {
                    element_type: TagType::Compound,
                    values: passengers,
                },
            ),
        ])
    }

    #[test]
    fn identities_are_transactional_and_compare_exact_snapshot_records() -> Result<()> {
        let parent = [1, 2, 3, 4];
        let passenger = [5, 6, 7, 8];
        let other = [9, 10, 11, 12];
        let marker = f64::from_bits(0x7ff8_0000_0000_0042);
        let original = vec![entity(parent, vec![entity(passenger, vec![], 0.0)], marker)];
        let same = original.clone();
        let changed = vec![entity(
            parent,
            vec![entity(passenger, vec![], 0.0)],
            f64::NAN,
        )];
        let duplicate = vec![entity(other, vec![entity(other, vec![], 0.0)], 0.0)];
        let missing = vec![Tag::Compound(vec![])];
        let extra = vec![entity(other, vec![], 0.0)];
        let reserved = [13, 14, 15, 16];
        let reserved_record = vec![entity(reserved, vec![], 0.0)];
        let mut ids = EntityIdentityIndex::default();
        ids.add_disjoint(&original)?;
        assert_eq!(
            ids.ids().collect::<BTreeSet<_>>(),
            BTreeSet::from([parent, passenger])
        );
        assert!(ids.add_disjoint(&same).is_err());
        ids.merge_equivalent_snapshot(&same)?;
        assert!(ids.merge_equivalent_snapshot(&changed).is_err());
        assert!(ids.add_disjoint(&duplicate).is_err());
        assert!(ids.add_disjoint(&missing).is_err());
        assert_eq!(
            ids.ids().collect::<BTreeSet<_>>(),
            BTreeSet::from([parent, passenger])
        );
        ids.add_disjoint(&extra)?;
        assert!(ids.reserve(other).is_err());
        ids.reserve(reserved)?;
        assert!(ids.merge_equivalent_snapshot(&reserved_record).is_err());
        Ok(())
    }

    #[test]
    fn malformed_and_duplicate_uuid_or_passenger_fields_are_rejected() {
        let id = [1, 2, 3, 4];
        let cases = vec![
            Tag::Int(1),
            Tag::Compound(vec![("UUID".into(), Tag::IntArray(vec![1, 2]))]),
            Tag::Compound(vec![
                ("UUID".into(), Tag::IntArray(id.to_vec())),
                ("UUID".into(), Tag::IntArray(id.to_vec())),
            ]),
            Tag::Compound(vec![
                ("UUID".into(), Tag::IntArray(id.to_vec())),
                ("Passengers".into(), Tag::Int(0)),
            ]),
            Tag::Compound(vec![
                ("UUID".into(), Tag::IntArray(id.to_vec())),
                (
                    "Passengers".into(),
                    Tag::List {
                        element_type: TagType::Int,
                        values: vec![],
                    },
                ),
            ]),
            Tag::Compound(vec![
                ("UUID".into(), Tag::IntArray(id.to_vec())),
                (
                    "Passengers".into(),
                    Tag::List {
                        element_type: TagType::End,
                        values: vec![],
                    },
                ),
                (
                    "Passengers".into(),
                    Tag::List {
                        element_type: TagType::End,
                        values: vec![],
                    },
                ),
            ]),
        ];
        for case in &cases {
            let mut ids = EntityIdentityIndex::default();
            assert!(ids.add_disjoint(std::slice::from_ref(case)).is_err());
            assert_eq!(ids.ids().count(), 0);
        }
    }
}
