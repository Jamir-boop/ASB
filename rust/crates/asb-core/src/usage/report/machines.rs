//! The machines of the report and the export: this one, the group members, and the imported copies in the ledger.

use std::collections::HashSet;
use std::sync::Arc;

use indexmap::IndexMap;

use crate::js;
use crate::names::{suggest_name, valid_name};
use crate::usage::buckets::{HourRecord, SessionUsage};
use crate::usage::ledger::{
    ExportDocument, HOUR_MS, Ledger, RecordKey, Records, SavedMachine, is_machine_id, merge_record, merge_records,
    rekey_records, valid_record,
};
use crate::usage::pricing::tier_tag;
use crate::usage::scan::safe_count;

/// The newest hourly records of a member reply.
pub const MAX_HOURLY_RECORDS: usize = 50_000;

/// This machine. Both texts are empty before ASB has its identity.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Machine {
    pub machine_id: String,
    pub name: String,
}

/// The progress of a scan.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ScanState {
    pub complete: bool,
    pub files: f64,
    pub scanned_files: f64,
}

/// A group member with its last usage reply. The group gives the same lists until a new reply comes.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Member {
    pub machine_id: String,
    pub name: String,
    pub is_online: bool,
    pub last_report_at_ms: f64,
    pub usage: Arc<Vec<HourRecord>>,
    pub sessions: Arc<Vec<SessionUsage>>,
    /// `None` for a member that never answered: it has no scan and adds nothing.
    pub scan: Option<ScanState>,
}

/// A member record comes from another machine: only an hour and token counts are used.
pub(super) fn is_valid_member_record(record: &HourRecord) -> bool {
    record.hour_ms.is_finite() && record.tokens.to_array().iter().all(|count| count.is_finite() && *count >= 0.0)
}

fn record_of(record: &HourRecord) -> (RecordKey, crate::usage::Tokens) {
    (RecordKey::new(record.hour_ms, record.app.clone(), record.model.clone()), record.tokens)
}

/// The usage parsers give tier tags from this hour. The ledger merges by the larger value per hour, app, and model, so the tagged parts of an
/// hour that the ledger has untagged would count two times: tags start after the last hour of an untagged ledger, or with its first tagged hour.
// shortcut: a backup of this machine imported after its ledger and cutoff file were lost can count the hours on one side of the cutoff two times (the larger-value merge cannot match tagged and untagged keys); keep the cutoff in the export format if that matters.
pub fn first_tier_hour(own: &Records, now_ms: f64) -> f64 {
    if own.is_empty() {
        return 0.0;
    }
    let tagged = own.keys().filter(|key| tier_tag(&key.model).is_some()).map(RecordKey::hour_ms);
    tagged.reduce(f64::min).unwrap_or_else(|| (now_ms / HOUR_MS).floor() * HOUR_MS + HOUR_MS)
}

/// The name of this machine in an export: a host name that is not a group name (or `This PC`) would make the file fail its own import.
pub fn export_name(name: &str) -> String {
    if valid_name(name) { name.to_owned() } else { suggest_name(name, []) }
}

/// The ledger keeps the current machine ID and name; an imported copy of this machine joins its own records: a copy with its ID, and a copy with
/// its export name (this machine under an old ID, from before `asb group reset-identity`). Returns whether anything changed.
pub fn adopt_self(ledger: &mut Ledger, Machine { machine_id, name }: &Machine) -> bool {
    if machine_id.is_empty() {
        return false;
    }
    let is_renamed = ledger.machine_id != *machine_id || ledger.name != *name;
    if is_renamed {
        ledger.machine_id.clone_from(machine_id);
        ledger.name.clone_from(name);
    }
    let export_name = export_name(name).to_lowercase();
    let records = &mut ledger.records;
    let count = ledger.machines.len();
    ledger.machines.retain(|id, copy| {
        let is_self = id == machine_id || copy.name.to_lowercase() == export_name;
        if is_self {
            rekey_records(&mut copy.records, records.iter());
            merge_records(Arc::make_mut(records), copy.records.iter());
        }
        !is_self
    });
    is_renamed || ledger.machines.len() != count
}

/// A member whose reply can go into the ledger.
pub fn can_keep_member(member: &Member, own_id: &str) -> bool {
    !member.usage.is_empty()
        && is_machine_id(&member.machine_id)
        && valid_name(&member.name)
        && member.machine_id != own_id
}

fn saved_machine<'a>(ledger: &'a mut Ledger, machine_id: &str, name: &str) -> &'a mut SavedMachine {
    ledger.machines.entry(machine_id.to_owned()).or_insert_with(|| SavedMachine {
        machine_id: machine_id.to_owned(),
        name: name.to_owned(),
        exported_at_ms: 0.0,
        records: Arc::default(),
    })
}

impl SavedMachine {
    /// Takes the name, the later time, and the records with the larger counts. Returns whether anything changed.
    fn update<'a>(
        &mut self,
        name: &str,
        at_ms: f64,
        records: impl IntoIterator<Item = (&'a RecordKey, &'a crate::usage::Tokens)>,
    ) -> bool {
        let grew = merge_records(Arc::make_mut(&mut self.records), records);
        if !grew && self.name == name && at_ms <= self.exported_at_ms {
            return false;
        }
        name.clone_into(&mut self.name);
        self.exported_at_ms = self.exported_at_ms.max(at_ms);
        true
    }
}

/// The member replies go into the ledger, so a member that is offline after a restart stays in the report and the export. Only valid records: one
/// bad tuple would make the next load set the whole file aside. Returns whether anything changed.
pub fn keep_member(ledger: &mut Ledger, member: &Member, now_ms: f64) -> bool {
    let target = saved_machine(ledger, &member.machine_id, &member.name);
    let valid: Vec<_> = member.usage.iter().filter(|record| is_valid_member_record(record)).map(record_of).collect();
    let valid =
        || valid.iter().filter(|(key, tokens)| valid_record(key, tokens, now_ms)).map(|(key, tokens)| (key, tokens));
    // A reply has the record models of the member: the saved copy moves the hours of the reply to them. A full reply can miss some records of
    // its oldest hour, so that hour does not move.
    let is_full = member.usage.len() >= MAX_HOURLY_RECORDS;
    let oldest_ms =
        if is_full { valid().map(|(key, _)| key.hour_ms()).fold(f64::INFINITY, f64::min) } else { f64::NEG_INFINITY };
    let has_moved = rekey_records(&mut target.records, valid().filter(|(key, _)| key.hour_ms() > oldest_ms));
    let at_ms = safe_count(&js::number(member.last_report_at_ms)).unwrap_or(0.0);
    target.update(&member.name, at_ms, valid()) || has_moved
}

/// Adds the machines of an export file. Returns whether anything changed.
pub fn import_machines(ledger: &mut Ledger, document: ExportDocument, own_id: &str) -> bool {
    let mut is_changed = false;
    for machine in document.machines {
        // An export from before a model rename does not add the old model again to the hours that the ledger has.
        let mut fresh = Arc::new(machine.records);
        if machine.machine_id == own_id {
            rekey_records(&mut fresh, ledger.records.iter());
            is_changed |= merge_records(Arc::make_mut(&mut ledger.records), fresh.iter());
            continue;
        }
        let target = saved_machine(ledger, &machine.machine_id, &machine.name);
        rekey_records(&mut fresh, target.records.iter());
        is_changed |= target.update(&machine.name, document.exported_at_ms, fresh.iter());
    }
    is_changed
}

/// A member's reply records, with the larger values of its imported records.
pub fn member_records(ledger: Option<&Ledger>, member: &Member) -> Records {
    let name = member.name.to_lowercase();
    let mut merged = Records::new();
    for copy in ledger.iter().flat_map(|ledger| ledger.machines.values()) {
        if copy.machine_id == member.machine_id || (!name.is_empty() && copy.name.to_lowercase() == name) {
            merge_records(&mut merged, copy.records.iter());
        }
    }
    for (key, tokens) in member.usage.iter().filter(|record| is_valid_member_record(record)).map(record_of) {
        merge_record(&mut merged, &key, &tokens);
    }
    merged
}

/// The imported machines that are neither this machine nor a member, by name.
pub fn imported_only(ledger: &Ledger, members: &[Member], own_id: &str) -> Vec<SavedMachine> {
    let known_ids: HashSet<&str> = members.iter().map(|member| member.machine_id.as_str()).chain([own_id]).collect();
    let known_names: HashSet<String> = members.iter().map(|member| member.name.to_lowercase()).collect();
    let mut grouped: IndexMap<String, SavedMachine> = IndexMap::new();
    for machine in ledger.machines.values() {
        let name = machine.name.to_lowercase();
        if known_ids.contains(machine.machine_id.as_str()) || known_names.contains(&name) {
            continue;
        }
        let Some(target) = grouped.get_mut(&name) else {
            grouped.insert(name, machine.clone());
            continue;
        };
        merge_records(Arc::make_mut(&mut target.records), machine.records.iter());
        if (machine.exported_at_ms, &machine.machine_id) > (target.exported_at_ms, &target.machine_id) {
            target.machine_id.clone_from(&machine.machine_id);
            target.name.clone_from(&machine.name);
            target.exported_at_ms = machine.exported_at_ms;
        }
    }
    let mut machines: Vec<_> = grouped.into_iter().collect();
    machines.sort_by(|(a_name, a), (b_name, b)| {
        js::locale_compare(a_name, b_name).then_with(|| a.machine_id.cmp(&b.machine_id))
    });
    machines.into_iter().map(|(_, machine)| machine).collect()
}
