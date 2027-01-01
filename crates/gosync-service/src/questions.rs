// Copyright (C) 2026 Himanshu Chauhan
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The questions of the first run, the same in every front end.

use crate::account::{DELETED_HERE, DELETED_ON_DRIVE, EDITED_ON_BOTH};
use crate::cloud::Cloud;
use crate::words::size;
use gosync_core::{BothChanged, OneSide, Rules};

/// The questions, and the summary after them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Step {
    #[default]
    Way,
    Files,
    Folders,
    Place,
    Edited,
    DeletedHere,
    DeletedOnDrive,
    Summary,
}

/// An answer with its name, and what it means.
pub type Choice<T> = (T, &'static str, &'static str);

/// Which way files go. True: both ways.
pub const WAYS: &[Choice<bool>] = &[
    (true, "Both ways", "Changes go in both directions."),
    (
        false,
        "Download only",
        "Nothing on Drive is ever changed. A file you delete here comes back.",
    ),
];

/// Where the content of the files is. True: files on demand.
pub const FILES: &[Choice<bool>] = &[
    (
        true,
        "Download when I open them",
        "You see all files, but they take no space until you open them. Needs \
            internet for that.",
    ),
    (
        false,
        "Keep everything on this computer",
        "All files are downloaded now and also work without internet.",
    ),
];

/// Adds what each answer means to the short names from the settings.
fn explain<T: Copy>(
    all: &[(T, &'static str)],
    about: impl Fn(T) -> &'static str,
) -> Vec<Choice<T>> {
    all.iter().map(|(v, name)| (*v, *name, about(*v))).collect()
}

pub fn edited() -> Vec<Choice<BothChanged>> {
    explain(EDITED_ON_BOTH, |v| match v {
        BothChanged::KeepBoth => {
            "The safest: nothing is replaced. The one from here gets a new \
                name."
        }
        BothChanged::Newest => {
            "The one that was saved last wins. The other goes to GoSync's \
                trash or stays in Drive's version history."
        }
        BothChanged::Drive => "The one from here goes to GoSync's trash.",
        BothChanged::Here => "Drive's stays in Drive's version history.",
    })
}

pub fn deleted_here() -> Vec<Choice<OneSide>> {
    explain(DELETED_HERE, |v| match v {
        OneSide::DeleteToo => "It goes to Drive's trash.",
        OneSide::BringBack => "It is downloaded again.",
    })
}

pub fn deleted_on_drive(two_way: bool) -> Vec<Choice<OneSide>> {
    explain(DELETED_ON_DRIVE, |v| match v {
        OneSide::DeleteToo => "It goes to GoSync's trash.",
        OneSide::BringBack if two_way => {
            "The file from here is uploaded again."
        }
        OneSide::BringBack => "The file stays on this computer.",
    })
}

impl Step {
    pub fn question(self) -> &'static str {
        match self {
            Step::Way => "How should GoSync work?",
            Step::Files => "Where should your files be?",
            Step::Folders => "Which folders?",
            Step::Place => "Where on this computer?",
            Step::Edited => "If a file was edited here and on Drive?",
            Step::DeletedHere => "If you delete a file on this computer?",
            Step::DeletedOnDrive => "If a file is deleted on Drive?",
            Step::Summary => "Ready to start",
        }
    }

    /// Its name in the summary.
    pub fn short(self) -> &'static str {
        match self {
            Step::Way => "Works",
            Step::Files => "Files",
            Step::Folders => "Folders",
            Step::Place => "On this computer",
            Step::Edited => "Edited on both",
            Step::DeletedHere => "Deleted here",
            Step::DeletedOnDrive => "Deleted on Drive",
            Step::Summary => "",
        }
    }
}

/// What was answered so far. Nothing is chosen for the user.
#[derive(Clone, Copy, Debug, Default)]
pub struct Answers {
    pub two_way: Option<bool>,
    /// Files are downloaded when they are opened.
    pub on_demand: Option<bool>,
    pub edited: Option<BothChanged>,
    pub deleted_here: Option<OneSide>,
    pub deleted_on_drive: Option<OneSide>,
    /// The folder on this computer has files in it already.
    pub taken: bool,
    /// The user wants to keep them, and has agreed to what that means for this
    /// way. With another way it means something else.
    pub keep: Option<bool>,
}

/// The name of the answer that was given.
fn named<T: PartialEq>(now: &Option<T>, all: &[(T, &'static str)]) -> String {
    let found = all.iter().find(|a| now.as_ref() == Some(&a.0));
    found.map_or("", |a| a.1).into()
}

impl Answers {
    /// The steps that these answers lead to. With "Download only", a file that
    /// is deleted here cannot be deleted on Drive, so there is nothing to ask.
    /// Neither with files on demand, where that only makes room.
    pub fn steps(&self) -> Vec<Step> {
        use Step::*;
        let mut all = vec![
            Way,
            Files,
            Folders,
            Place,
            Edited,
            DeletedHere,
            DeletedOnDrive,
            Summary,
        ];
        if self.two_way == Some(false) || self.demand() {
            all.retain(|s| *s != DeletedHere)
        }
        if !cfg!(unix) {
            all.retain(|s| *s != Files)
        }
        all
    }

    pub fn demand(&self) -> bool {
        self.on_demand == Some(true)
    }

    /// Whether this question has an answer. The folders and the path of the
    /// place are not kept here.
    pub fn has(&self, s: Step) -> bool {
        match s {
            Step::Way => self.two_way.is_some(),
            Step::Files => self.on_demand.is_some() || !cfg!(unix),
            Step::Edited => self.edited.is_some(),
            Step::DeletedHere => self.deleted_here.is_some(),
            Step::DeletedOnDrive => self.deleted_on_drive.is_some(),
            Step::Place => {
                !self.taken
                    || (self.keep.is_some() && self.keep == self.two_way)
            }
            Step::Folders | Step::Summary => true,
        }
    }

    /// The user has agreed to keep the files that are there already.
    pub fn keeps(&self) -> bool {
        self.taken && self.has(Step::Place)
    }

    /// Where to go after a change that was made from the summary: a new way
    /// may bring a new question.
    pub fn after_change(&self) -> Step {
        let open = self.steps().into_iter().find(|s| !self.has(*s));
        open.unwrap_or(Step::Summary)
    }

    /// Everything together, once all questions are answered.
    pub fn all(&self) -> Option<(bool, Rules)> {
        let two_way = self.two_way?;
        if !self.has(Step::Files) {
            return None;
        }
        Some((
            two_way,
            Rules {
                both_changed: self.edited?,
                // Not asked: the one that never deletes anything on Drive, even
                // if the user switches to both ways later.
                deleted_here: if two_way && !self.demand() {
                    self.deleted_here?
                } else {
                    OneSide::BringBack
                },
                deleted_on_drive: self.deleted_on_drive?,
            },
        ))
    }

    /// The answer in the summary, for a question that is kept here.
    pub fn told(&self, s: Step) -> String {
        match s {
            Step::Way => {
                let all: Vec<_> = WAYS.iter().map(|w| (w.0, w.1)).collect();
                named(&self.two_way, &all)
            }
            Step::Files => {
                let all: Vec<_> = FILES.iter().map(|w| (w.0, w.1)).collect();
                named(&self.on_demand, &all)
            }
            Step::Edited => named(&self.edited, EDITED_ON_BOTH),
            Step::DeletedHere => named(&self.deleted_here, DELETED_HERE),
            Step::DeletedOnDrive => {
                named(&self.deleted_on_drive, DELETED_ON_DRIVE)
            }
            _ => String::new(),
        }
    }
}

/// Whether the chosen files fit on the disk. Leaves some room, like the engine
/// does.
pub fn fits(need: u64, free: Option<u64>) -> bool {
    free.is_none_or(|f| f > need.saturating_add(500_000_000))
}

/// "12 GB to download, 200 GB free on this disk"
pub fn room(
    need: u64,
    free: Option<u64>,
    on_demand: bool,
    cloud: Cloud,
) -> String {
    let (need, free) = (size(need), free.map_or("?".into(), size));
    if on_demand {
        let there = cloud.say("on Drive");
        format!(
            "{need} {there}, downloaded only when you open it. {free} free on \
                this disk"
        )
    } else {
        format!("{need} to download, {free} free on this disk")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn download_only_asks_less_and_never_deletes_on_drive() {
        let mut a = Answers::default();
        assert_eq!(a.steps().len(), 8);
        assert!(a.all().is_none());
        a.two_way = Some(false);
        a.edited = Some(BothChanged::KeepBoth);
        a.deleted_on_drive = Some(OneSide::DeleteToo);
        assert_eq!(a.after_change(), Step::Files);
        assert!(a.all().is_none(), "where the files are was not asked");
        a.on_demand = Some(false);
        assert_eq!(a.steps().len(), 7);
        assert_eq!(a.after_change(), Step::Summary);
        assert_eq!(a.all().unwrap().1.deleted_here, OneSide::BringBack);

        // A change of mind brings the question that was left out.
        a.two_way = Some(true);
        assert_eq!(a.after_change(), Step::DeletedHere);
        assert!(a.all().is_none());
        a.deleted_here = Some(OneSide::DeleteToo);
        assert_eq!(a.all().unwrap().1.deleted_here, OneSide::DeleteToo);

        // And an answer from before does not count for "Download only".
        a.two_way = Some(false);
        assert_eq!(a.all().unwrap().1.deleted_here, OneSide::BringBack);
    }

    #[test]
    fn files_on_demand_never_delete_on_drive() {
        let mut a = Answers {
            two_way: Some(true),
            on_demand: Some(false),
            edited: Some(BothChanged::KeepBoth),
            deleted_here: Some(OneSide::DeleteToo),
            deleted_on_drive: Some(OneSide::DeleteToo),
            ..Default::default()
        };
        assert!(a.steps().contains(&Step::DeletedHere));
        assert_eq!(a.all().unwrap().1.deleted_here, OneSide::DeleteToo);
        a.on_demand = Some(true);
        assert!(!a.steps().contains(&Step::DeletedHere));
        assert_eq!(a.all().unwrap().1.deleted_here, OneSide::BringBack);
    }

    #[test]
    fn whoever_agreed_to_download_only_is_asked_again() {
        let mut a = Answers {
            two_way: Some(false),
            on_demand: Some(false),
            edited: Some(BothChanged::KeepBoth),
            deleted_here: Some(OneSide::BringBack),
            deleted_on_drive: Some(OneSide::DeleteToo),
            ..Default::default()
        };
        assert!(a.has(Step::Place) && !a.keeps());
        a.taken = true;
        assert_eq!(a.after_change(), Step::Place);
        a.keep = a.two_way;
        assert!(a.after_change() == Step::Summary && a.keeps());
        // now the files would go up
        a.two_way = Some(true);
        assert!(a.after_change() == Step::Place && !a.keeps());
    }
}
