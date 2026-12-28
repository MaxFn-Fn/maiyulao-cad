//! DXF roundtrip carriers of ACAD_TABLE, which a DWG from R2010 on does not hold.
//!
//! A DXF file keeps the modern content of a table (cell data types, value and
//! content formats, where each cell's content sits) outside the table record:
//! the table's extension dictionary lists an XRECORD under
//! `ACAD_XREC_ROUNDTRIP` whose `102 ACAD_ROUNDTRIP_2008_TABLE_ENTITY` section
//! points to a TABLECONTENT (360) and a TABLEGEOMETRY (361) object. The reader
//! merges both into the table record. A DWG from R2010 on (AC1024+) stores that
//! content in the table record itself, so in such a file the carriers stand for
//! nothing: AutoCAD discards them once the table is recomposed, and BricsCAD
//! `AUDIT` reports an `AcDbDictionary` error on a table extension dictionary
//! that still lists them (#853).
//!
//! The pinned acadrust drops R2010+ roundtrip records of visual and table
//! styles only (`prepare_roundtrip_records`), never those of a table entity.
//! Only the encoder sees the native form: [`prepare`] drops the carriers from
//! the copy that is written, and [`Native::align`] checks that the saved
//! drawing holds none of them, then puts the model's carriers back into the
//! readback so every later check compares the model with the model, as for
//! annotation storage. Remove this module once acadrust drops them itself.
//!
//! A carrier is dropped only when the table record already holds all it
//! carries: a whole table (not broken into parts drawn by further tables)
//! whose content and geometry objects belong to the record and match the table
//! row for row and cell for cell, as the reader merged them. Any other carrier
//! is written as it is, since dropping it would lose what the record cannot
//! hold. The (possibly empty) extension dictionary stays on the table, as
//! acadrust keeps it for a table style.

use crate::CadError;
use acadrust::{
    entities::Table,
    objects::{DataObjectData, ObjectType, XRecordEntry, XRecordValue},
    CadDocument, DxfVersion, EntityType, Handle,
};
use std::collections::HashMap;
use std::ops::Range;

const RECORD_KEY: &str = "ACAD_XREC_ROUNDTRIP";
const MARKER: &str = "ACAD_ROUNDTRIP_2008_TABLE_ENTITY";

fn loss(reason: impl std::fmt::Display) -> CadError {
    CadError::lossy_write_refused(format!("DWG table roundtrip: {reason}"))
}

/// The entries of the table section of a roundtrip record: from its marker to
/// the next section marker, as acadrust reads it.
fn section(entries: &[XRecordEntry]) -> Option<Range<usize>> {
    let start = entries
        .iter()
        .position(|entry| entry.code == 102 && entry.value.as_string() == Some(MARKER))?;
    let end = entries[start + 1..]
        .iter()
        .position(|entry| entry.code == 102)
        .map_or(entries.len(), |offset| start + 1 + offset);
    Some(start..end)
}

/// What the native form of one table leaves out.
#[derive(Debug)]
struct Carrier {
    table: Handle,
    dictionary: Handle,
    record: Handle,
    /// The record holds this table's section only, so it goes as a whole
    /// together with its dictionary entry; otherwise only the section goes.
    whole_record: bool,
    /// The TABLECONTENT and TABLEGEOMETRY objects the record owns.
    owned: Vec<Handle>,
    /// Fields the TABLECONTENT owns. The table names them, and in a DWG the
    /// table owns its fields, so they pass to the table.
    fields: Vec<Handle>,
}

fn cell_count(table: &Table) -> usize {
    table.rows.iter().map(|row| row.cells.len()).sum()
}

/// The content object has the shape of the table, as the reader merged it.
fn same_shape(table: &Table, content: &Table) -> bool {
    content.columns.len() == table.columns.len()
        && content.rows.len() == table.rows.len()
        && content
            .rows
            .iter()
            .zip(&table.rows)
            .all(|(a, b)| a.cells.len() == b.cells.len())
}

/// The carrier of `table` when the table record holds everything it carries.
fn carrier(doc: &CadDocument, table: &Table) -> Option<Carrier> {
    let handle = table.common.handle;
    let dictionary = doc.extension_dictionary_handle(handle)?;
    let Some(ObjectType::Dictionary(entries)) = doc.objects.get(&dictionary) else {
        return None;
    };
    let record = entries.get(RECORD_KEY)?;
    let Some(ObjectType::XRecord(xrecord)) = doc.objects.get(&record) else {
        return None;
    };
    if xrecord.owner != dictionary {
        return None;
    }
    let range = section(&xrecord.entries)?;
    let whole_record = range.start == 0 && range.end == xrecord.entries.len();
    if whole_record && xrecord.xdictionary_handle.is_some() {
        return None;
    }
    let entries = &xrecord.entries[range];
    // A broken table (70 = 1) lists the further tables drawing its parts
    // (330), and its content has the rows of all of them.
    let broken = entries.iter().any(|entry| {
        entry.code == 330 || (entry.code == 70 && entry.value == XRecordValue::Int16(1))
    });
    if broken {
        return None;
    }
    let mut owned = Vec::new();
    for code in [360, 361] {
        let Some(entry) = entries.iter().find(|entry| entry.code == code) else {
            continue;
        };
        let target = entry.value.as_handle()?;
        if target.is_null() {
            continue;
        }
        let merged = match (code, doc.objects.get(&target)) {
            (360, Some(ObjectType::TableContent(content))) => {
                content.common.owner_handle == record
                    && content.common.xdictionary_handle.is_none()
                    && same_shape(table, content)
            }
            (361, Some(ObjectType::DataObject(object))) => {
                object.owner == record
                    && object.xdictionary_handle.is_none()
                    && matches!(&object.data, DataObjectData::TableGeometry(geometry)
                        if geometry.rows as usize == table.rows.len()
                            && geometry.columns as usize == table.columns.len()
                            && geometry.cells.len() == cell_count(table))
            }
            _ => false,
        };
        if !merged {
            return None;
        }
        owned.push(target);
    }
    let mut fields: Vec<Handle> = match owned.first() {
        Some(content) if matches!(doc.objects.get(content), Some(ObjectType::TableContent(_))) => doc
            .objects
            .iter()
            .filter_map(|(field, object)| match object {
                ObjectType::Field(object) if object.owner == *content => Some(*field),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    };
    fields.sort();
    Some(Carrier {
        table: handle,
        dictionary,
        record,
        whole_record,
        owned,
        fields,
    })
}

/// The drawing as an R2010+ DWG holds it, and what it left out.
#[derive(Debug)]
pub(super) struct Native {
    pub doc: CadDocument,
    carriers: Vec<Carrier>,
}

/// The native form of a drawing written as a DWG from R2010 on, if it differs
/// from the drawing.
pub(super) fn prepare(doc: &CadDocument) -> Option<Native> {
    if doc.version < DxfVersion::AC1024 {
        return None;
    }
    let mut carriers: Vec<Carrier> = doc
        .entities()
        .filter_map(|entity| match entity {
            EntityType::Table(table) => carrier(doc, table),
            _ => None,
        })
        .collect();
    // A record or object claimed by two tables belongs to neither alone.
    let mut claims: HashMap<Handle, usize> = HashMap::new();
    for c in &carriers {
        for h in std::iter::once(&c.record).chain(&c.owned) {
            *claims.entry(*h).or_default() += 1;
        }
    }
    carriers.retain(|c| std::iter::once(&c.record).chain(&c.owned).all(|h| claims[h] == 1));
    if carriers.is_empty() {
        return None;
    }
    carriers.sort_by_key(|c| c.table);
    let mut native = doc.clone();
    for c in &carriers {
        strip(&mut native, c);
    }
    Some(Native {
        doc: native,
        carriers,
    })
}

fn strip(doc: &mut CadDocument, c: &Carrier) {
    if c.whole_record {
        if let Some(ObjectType::Dictionary(dictionary)) = doc.objects.get_mut(&c.dictionary) {
            dictionary.entries.retain(|(_, h)| *h != c.record);
            dictionary
                .hard_owner_entries
                .retain(|key| !key.eq_ignore_ascii_case(RECORD_KEY));
        }
        doc.objects.remove(&c.record);
    } else if let Some(ObjectType::XRecord(record)) = doc.objects.get_mut(&c.record) {
        if let Some(range) = section(&record.entries) {
            record.entries.drain(range);
            record.synchronize_object_references();
        }
    }
    for h in &c.owned {
        doc.objects.remove(h);
    }
    for h in &c.fields {
        if let Some(ObjectType::Field(field)) = doc.objects.get_mut(h) {
            field.owner = c.table;
        }
    }
}

impl Native {
    /// Check that `read`, the saved drawing reopened, holds the native form of
    /// each table, then give it back the carriers of `expected`, the model.
    pub(super) fn align(&self, expected: &CadDocument, read: &mut CadDocument) -> Result<(), CadError> {
        for c in &self.carriers {
            self.check(c, read)?;
        }
        for c in &self.carriers {
            restore(c, expected, read)?;
        }
        Ok(())
    }

    fn check(&self, c: &Carrier, read: &CadDocument) -> Result<(), CadError> {
        if !matches!(read.get_entity(c.table), Some(EntityType::Table(_))) {
            return Err(loss(format!("lost table {}", c.table)));
        }
        let Some(ObjectType::Dictionary(dictionary)) = read.objects.get(&c.dictionary) else {
            return Err(loss(format!("lost extension dictionary of table {}", c.table)));
        };
        let saved = dictionary.get(RECORD_KEY);
        if c.whole_record {
            if saved.is_some() || read.objects.contains_key(&c.record) {
                return Err(loss(format!("roundtrip record kept on table {}", c.table)));
            }
        } else {
            let native = match self.doc.objects.get(&c.record) {
                Some(ObjectType::XRecord(record)) => &record.entries,
                _ => return Err(loss(format!("missing roundtrip record {}", c.record))),
            };
            match read.objects.get(&c.record) {
                Some(ObjectType::XRecord(record))
                    if saved == Some(c.record) && &record.entries == native => {}
                _ => {
                    return Err(loss(format!(
                        "roundtrip record of table {} changed",
                        c.table
                    )))
                }
            }
        }
        if let Some(h) = c.owned.iter().find(|h| read.objects.contains_key(h)) {
            return Err(loss(format!("table roundtrip object {h} kept")));
        }
        for h in &c.fields {
            match read.objects.get(h) {
                Some(ObjectType::Field(field)) if field.owner == c.table => {}
                _ => return Err(loss(format!("field {h} of table {} not owned by it", c.table))),
            }
        }
        Ok(())
    }
}

fn restore(c: &Carrier, expected: &CadDocument, read: &mut CadDocument) -> Result<(), CadError> {
    let missing = |h: Handle| loss(format!("model object {h} missing"));
    let model = expected.objects.get(&c.record).ok_or_else(|| missing(c.record))?;
    if c.whole_record {
        let Some(ObjectType::Dictionary(original)) = expected.objects.get(&c.dictionary) else {
            return Err(missing(c.dictionary));
        };
        let (index, key) = original
            .entries
            .iter()
            .enumerate()
            .find(|(_, (_, h))| *h == c.record)
            .map(|(index, (key, _))| (index, key.clone()))
            .ok_or_else(|| missing(c.record))?;
        let hard_owner = original
            .hard_owner_entries
            .iter()
            .find(|entry| entry.eq_ignore_ascii_case(RECORD_KEY))
            .cloned();
        if let Some(ObjectType::Dictionary(dictionary)) = read.objects.get_mut(&c.dictionary) {
            let at = index.min(dictionary.entries.len());
            dictionary.entries.insert(at, (key, c.record));
            dictionary.hard_owner_entries.extend(hard_owner);
        }
    }
    read.objects.insert(c.record, model.clone());
    for h in &c.owned {
        let object = expected.objects.get(h).ok_or_else(|| missing(*h))?;
        read.objects.insert(*h, object.clone());
    }
    for h in &c.fields {
        let Some(ObjectType::Field(model)) = expected.objects.get(h) else {
            return Err(missing(*h));
        };
        if let Some(ObjectType::Field(field)) = read.objects.get_mut(h) {
            field.owner = model.owner;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use acadrust::{objects::Field, DwgReader, DwgWriter, DxfReader, DxfWriter, Vector3};

    /// A drawing with one table, written as a DXF of `version` and read back,
    /// whatever that DXF carries.
    fn through_dxf(version: DxfVersion) -> (CadDocument, Handle) {
        let mut doc = CadDocument::with_version(version);
        let mut table = Table::new(Vector3::new(10.0, 20.0, 0.0), 2, 3);
        table.rows[0].cells[0].set_text("A1");
        table.rows[1].cells[2].set_text("C2");
        let handle = doc.add_entity(EntityType::Table(Box::new(table))).unwrap();
        let mut bytes = Vec::new();
        DxfWriter::new(&doc)
            .write_to_writer(std::io::Cursor::new(&mut bytes))
            .unwrap();
        let doc = DxfReader::from_reader(std::io::Cursor::new(bytes))
            .unwrap()
            .read()
            .unwrap();
        (doc, handle)
    }

    /// A drawing with one table, as a DXF of `version` reads: the table has
    /// its roundtrip carrier. acadrust writes the carrier from R2007 (AC1021)
    /// on only, so `version` must be one of those.
    fn from_dxf(version: DxfVersion) -> (CadDocument, Handle) {
        assert!(
            version >= DxfVersion::AC1021,
            "{version:?}: a DXF before R2007 has no table roundtrip carrier"
        );
        let (doc, handle) = through_dxf(version);
        assert!(record_of(&doc, handle).is_some(), "the DXF must carry the table roundtrip record");
        (doc, handle)
    }

    fn record_of(doc: &CadDocument, table: Handle) -> Option<Handle> {
        let dictionary = doc.extension_dictionary_handle(table)?;
        let Some(ObjectType::Dictionary(entries)) = doc.objects.get(&dictionary) else {
            return None;
        };
        let record = entries.get(RECORD_KEY)?;
        match doc.objects.get(&record) {
            Some(ObjectType::XRecord(x)) if section(&x.entries).is_some() => Some(record),
            _ => None,
        }
    }

    fn table_objects(doc: &CadDocument) -> usize {
        doc.objects
            .values()
            .filter(|o| match o {
                ObjectType::TableContent(_) => true,
                ObjectType::DataObject(d) => matches!(d.data, DataObjectData::TableGeometry(_)),
                _ => false,
            })
            .count()
    }

    fn reopen(doc: &CadDocument) -> CadDocument {
        let bytes = DwgWriter::write_to_vec(doc).unwrap();
        DwgReader::from_stream(std::io::Cursor::new(bytes))
            .read()
            .unwrap()
    }

    #[test]
    fn r2010_dwg_drops_whole_table_roundtrip_carrier() {
        for version in [DxfVersion::AC1024, DxfVersion::AC1027, DxfVersion::AC1032] {
            let (doc, table) = from_dxf(version);
            let objects = table_objects(&doc);
            assert_eq!(objects, 2, "{version:?}: content and geometry objects");
            // The pinned acadrust writes the carrier as it is (the upstream
            // half of #853). Once this fails, acadrust drops it itself and
            // this module can go.
            assert!(record_of(&reopen(&doc), table).is_some(), "{version:?}");

            let native = prepare(&doc).expect("a merged whole table has a native form");
            assert!(record_of(&native.doc, table).is_none(), "{version:?}");
            assert_eq!(table_objects(&native.doc), 0, "{version:?}");
            // Nothing else changes, the table record keeps its content and
            // its extension dictionary, and the model is untouched.
            assert_eq!(native.doc.objects.len() + 3, doc.objects.len(), "{version:?}");
            assert_eq!(native.doc.get_entity(table), doc.get_entity(table), "{version:?}");
            assert!(record_of(&doc, table).is_some());

            let mut read = reopen(&native.doc);
            assert!(record_of(&read, table).is_none(), "{version:?}: saved without carrier");
            assert_eq!(table_objects(&read), 0, "{version:?}");
            let Some(EntityType::Table(saved)) = read.get_entity(table) else {
                panic!("{version:?}: table lost");
            };
            assert_eq!(saved.rows[0].cells[0].text_value(), "A1");
            assert_eq!(saved.rows[1].cells[2].text_value(), "C2");

            native.align(&doc, &mut read).unwrap();
            assert_eq!(record_of(&read, table), record_of(&doc, table), "{version:?}");
            assert_eq!(table_objects(&read), objects, "{version:?}");
            let dictionary = doc.extension_dictionary_handle(table).unwrap();
            assert_eq!(read.objects.get(&dictionary), doc.objects.get(&dictionary), "{version:?}");
        }
    }

    #[test]
    fn fields_of_the_content_pass_to_the_table() {
        let (mut doc, table) = from_dxf(DxfVersion::AC1027);
        let content = doc
            .objects
            .iter()
            .find_map(|(h, o)| matches!(o, ObjectType::TableContent(_)).then_some(*h))
            .unwrap();
        let owner_of = |doc: &CadDocument, h: Handle| match doc.objects.get(&h) {
            Some(ObjectType::Field(f)) => Some(f.owner),
            _ => None,
        };
        let handle = doc.allocate_handle();
        let field = Field {
            handle,
            owner: content,
            ..Field::default()
        };
        doc.objects.insert(handle, ObjectType::Field(Box::new(field)));
        // Control: a field the content does not own (here, one of the named
        // object dictionary's field list) is no carrier and keeps its owner.
        let other = doc.allocate_handle();
        let foreign_owner = doc.header.named_objects_dict_handle;
        let field = Field {
            handle: other,
            owner: foreign_owner,
            ..Field::default()
        };
        doc.objects.insert(other, ObjectType::Field(Box::new(field)));

        let native = prepare(&doc).unwrap();
        assert_eq!(owner_of(&native.doc, handle), Some(table));
        assert_eq!(owner_of(&native.doc, other), Some(foreign_owner));
        // The model itself is never touched.
        assert_eq!(owner_of(&doc, handle), Some(content));

        let mut read = native.doc.clone();
        native.align(&doc, &mut read).unwrap();
        assert_eq!(owner_of(&read, handle), Some(content));
        assert_eq!(owner_of(&read, other), Some(foreign_owner));

        // A saved drawing whose field was not passed to the table is refused.
        let mut stale = native.doc.clone();
        if let Some(ObjectType::Field(f)) = stale.objects.get_mut(&handle) {
            f.owner = content;
        }
        let err = native.align(&doc, &mut stale).unwrap_err();
        assert!(err.to_string().contains("not owned by it"), "{err}");
    }

    #[test]
    fn only_an_r2010_dwg_leaves_the_carrier_out() {
        // A DXF before R2007 has no carrier at all (acadrust writes it from
        // AC1021 on), so there is nothing to leave out.
        let (doc, table) = through_dxf(DxfVersion::AC1018);
        assert!(record_of(&doc, table).is_none());
        assert_eq!(table_objects(&doc), 0);
        assert!(prepare(&doc).is_none());

        // An R2007 drawing has the carrier, and a DWG before R2010 keeps it:
        // its table record has no room for the modern content.
        let (doc, table) = from_dxf(DxfVersion::AC1021);
        assert_eq!(table_objects(&doc), 2);
        assert!(prepare(&doc).is_none());

        // Control: the very same drawing saved as R2010 has its carrier left
        // out, so the version alone decides.
        let mut r2010 = doc.clone();
        r2010.version = DxfVersion::AC1024;
        let native = prepare(&r2010).expect("an R2010 DWG holds the table content itself");
        assert!(record_of(&native.doc, table).is_none());
        assert_eq!(table_objects(&native.doc), 0);
    }

    #[test]
    fn carriers_the_table_record_cannot_hold_are_kept() {
        // A content object the reader could not merge (another shape).
        let (mut doc, _) = from_dxf(DxfVersion::AC1027);
        for object in doc.objects.values_mut() {
            if let ObjectType::TableContent(content) = object {
                content.rows.pop();
            }
        }
        assert!(prepare(&doc).is_none());
        // A broken table: its content has the rows of every part.
        let (mut doc, table) = from_dxf(DxfVersion::AC1027);
        let record = record_of(&doc, table).unwrap();
        let Some(ObjectType::XRecord(x)) = doc.objects.get_mut(&record) else {
            unreachable!()
        };
        let flag = x.entries.iter_mut().find(|e| e.code == 70).unwrap();
        flag.value = XRecordValue::Int16(1);
        assert!(prepare(&doc).is_none());
        // A content object some other record owns.
        let (mut doc, _) = from_dxf(DxfVersion::AC1027);
        for object in doc.objects.values_mut() {
            if let ObjectType::TableContent(content) = object {
                content.common.owner_handle = Handle::NULL;
            }
        }
        assert!(prepare(&doc).is_none());
    }

    #[test]
    fn a_record_with_other_sections_keeps_them() {
        let (mut doc, table) = from_dxf(DxfVersion::AC1027);
        let record = record_of(&doc, table).unwrap();
        let Some(ObjectType::XRecord(x)) = doc.objects.get_mut(&record) else {
            unreachable!()
        };
        x.entries.push(XRecordEntry::string(102, "ACAD_ROUNDTRIP_OTHER"));
        x.entries.push(XRecordEntry::int32(90, 7));
        let native = prepare(&doc).unwrap();
        let Some(ObjectType::XRecord(kept)) = native.doc.objects.get(&record) else {
            panic!("record with another section must stay");
        };
        assert_eq!(
            kept.entries,
            vec![
                XRecordEntry::string(102, "ACAD_ROUNDTRIP_OTHER"),
                XRecordEntry::int32(90, 7)
            ]
        );
        assert_eq!(table_objects(&native.doc), 0);
        let mut read = native.doc.clone();
        native.align(&doc, &mut read).unwrap();
        assert_eq!(read.objects.get(&record), doc.objects.get(&record));
    }

    #[test]
    fn align_refuses_a_saved_drawing_that_kept_the_carrier() {
        let (doc, table) = from_dxf(DxfVersion::AC1027);
        let native = prepare(&doc).unwrap();
        let mut read = reopen(&doc);
        let err = native.align(&doc, &mut read).unwrap_err();
        assert!(err.to_string().contains("roundtrip record kept"), "{err}");
        assert!(record_of(&read, table).is_some());
    }

    #[test]
    fn dxf_sourced_table_saves_as_r2010_dwg_without_carrier() {
        let (doc, table) = from_dxf(DxfVersion::AC1027);
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("table.dwg");
        super::super::publish_document_checked_typed(
            &out,
            true,
            super::super::PublishMode::CreateNew,
            None,
            &doc,
            |read| {
                let issues = super::super::writeback_differences(&doc, read);
                assert!(issues.is_empty(), "{issues:?}");
                Ok(())
            },
        )
        .unwrap();
        let saved = DwgReader::from_file(&out).unwrap().read().unwrap();
        assert!(record_of(&saved, table).is_none());
        assert_eq!(table_objects(&saved), 0);
        assert!(matches!(saved.get_entity(table), Some(EntityType::Table(_))));
    }
}
