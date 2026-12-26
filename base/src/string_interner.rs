use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;
use core::cmp::Ordering;
use core::hash::Hash;
use core::marker::PhantomData;

/// Strong-type for accessing interned channel names or callback names
#[derive(Debug)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(transparent, bound = ""))]
pub struct InternId<MarkerType> {
    id: u32,
    #[cfg_attr(feature = "serde", serde(skip))]
    _marker: PhantomData<MarkerType>,
}

impl<MarkerType> Clone for InternId<MarkerType> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<MarkerType> Copy for InternId<MarkerType> {}

impl<MarkerType> InternId<MarkerType> {
    pub fn index(self) -> usize {
        self.id as usize
    }
    /// Decode an ID; its presence must be checked against the matching table.
    pub fn from_index(index: usize) -> Option<Self> {
        u32::try_from(index).ok().map(Self::new)
    }
    fn new(id: u32) -> InternId<MarkerType> {
        InternId {
            id,
            _marker: Default::default(),
        }
    }
}

impl<MarkerType> PartialEq for InternId<MarkerType> {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}

impl<MarkerType> Eq for InternId<MarkerType> {}

impl<MarkerType> PartialOrd for InternId<MarkerType> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl<MarkerType> Ord for InternId<MarkerType> {
    fn cmp(&self, other: &Self) -> Ordering {
        self.id.cmp(&other.id)
    }
}

impl<MarkerType> Hash for InternId<MarkerType> {
    fn hash<H: core::hash::Hasher>(&self, state: &mut H) {
        self.id.hash(state);
    }
}

/// Bidirectional map for looking up data given ID, or ID given data
#[derive(Clone, Debug)]
pub struct StringInterner<InternType> {
    id_to_data: BTreeMap<InternId<InternType>, String>,
    data_to_id: BTreeMap<String, InternId<InternType>>,
}

impl<InternType> StringInterner<InternType> {
    pub fn new() -> Self {
        StringInterner {
            id_to_data: BTreeMap::new(),
            data_to_id: BTreeMap::new(),
        }
    }

    pub fn intern(&mut self, value: &str) -> InternId<InternType> {
        if let Some(&intern_id) = self.data_to_id.get(value) {
            return intern_id;
        }
        // IDs are just the entry in the map. u32 max strings would be a _huge_ amount,
        // so u32 is fine.
        let id = InternId::new(self.data_to_id.len() as u32);

        self.id_to_data.insert(id, value.into());
        self.data_to_id.insert(value.into(), id);

        id
    }

    /// Append names from another table without changing existing IDs.
    /// New names are appended in sorted order for a stable ID space.
    pub fn extend_from(&mut self, other: &Self) {
        let mut missing: Vec<&str> = other
            .names()
            .filter(|name| self.lookup_by_value(name).is_none())
            .collect();
        missing.sort_unstable();
        for name in missing {
            self.intern(name);
        }
    }

    pub fn len(&self) -> usize {
        self.id_to_data.len()
    }

    pub fn is_empty(&self) -> bool {
        self.id_to_data.is_empty()
    }

    pub fn lookup_by_id(&self, intern_id: InternId<InternType>) -> &str {
        self.id_to_data
            .get(&intern_id)
            .expect("InternIds should guarantee that values are always present")
    }
    pub fn try_lookup_by_id(&self, intern_id: InternId<InternType>) -> Option<&str> {
        self.id_to_data.get(&intern_id).map(String::as_str)
    }
    /// Names in ID order, suitable for a stable persisted lookup table.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        (0..self.id_to_data.len()).map(|index| self.lookup_by_id(InternId::new(index as u32)))
    }

    /// May not return an ID since we're using possibly un-interned strings
    pub fn lookup_by_value(&self, value: &str) -> Option<InternId<InternType>> {
        self.data_to_id.get(value).copied()
    }

    /// Minimizes size before passing to users, should not increase in size since users willlll
    /// get this as immutable
    pub fn shrink_to_fit(&mut self) {
        // BTreeMap has no shrink_to_fit; rebuilding releases excess nodes.
        let id_to_data = core::mem::take(&mut self.id_to_data);
        let data_to_id = core::mem::take(&mut self.data_to_id);
        self.id_to_data = id_to_data.into_iter().collect();
        self.data_to_id = data_to_id.into_iter().collect();
    }
}

#[cfg(feature = "serde")]
impl<T> serde::Serialize for StringInterner<T> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_seq(self.names())
    }
}
#[cfg(feature = "serde")]
impl<'de, T> serde::Deserialize<'de> for StringInterner<T> {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let names = <Vec<String> as serde::Deserialize>::deserialize(deserializer)?;
        let mut table = Self::new();
        for name in names {
            if table.lookup_by_value(&name).is_some() {
                return Err(serde::de::Error::custom("duplicate interned name"));
            }
            table.intern(&name);
        }
        Ok(table)
    }
}

impl<InternType> Default for StringInterner<InternType> {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use crate::string_interner::StringInterner;

    #[derive(Debug)]
    struct DummyMarker {}
    type TestInterner = StringInterner<DummyMarker>;

    #[test]
    fn test_intern() {
        let mut interner = TestInterner::new();
        let interned_hello = interner.intern("hello");
        let interned_world = interner.intern("world");
        interner.shrink_to_fit();

        assert_eq!(interner.len(), 2);
        assert!(!interner.is_empty());
        assert_eq!(interner.lookup_by_id(interned_hello), "hello");
        assert_eq!(interner.lookup_by_id(interned_world), "world");

        assert_eq!(interner.lookup_by_value("hello").unwrap(), interned_hello);
        assert_eq!(interner.lookup_by_value("world").unwrap(), interned_world);
        assert!(interner.lookup_by_value("not-there").is_none());
    }

    #[test]
    fn extend_from_preserves_ids_and_appends_sorted_new_names() {
        let mut base = TestInterner::new();
        let base_a = base.intern("a");
        let base_c = base.intern("c");

        let mut extra = TestInterner::new();
        extra.intern("c");
        extra.intern("b");
        extra.intern("d");
        extra.intern("a");

        base.extend_from(&extra);

        assert_eq!(base.lookup_by_id(base_a), "a");
        assert_eq!(base.lookup_by_id(base_c), "c");
        assert_eq!(base.lookup_by_value("a"), Some(base_a));
        assert_eq!(base.lookup_by_value("c"), Some(base_c));
        assert_eq!(
            base.names().collect::<alloc::vec::Vec<_>>(),
            ["a", "c", "b", "d"]
        );
    }
}
