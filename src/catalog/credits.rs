use super::{
    BrowseLink, Track, TrackDetails, entries,
    json::{single_spaced, valid_artist_id, valid_show_id},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashSet;

/// A linked run takes its label from its own endpoint.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub(crate) enum CreditRun {
    Plain(String),
    Link(#[serde(deserialize_with = "saved_artist_link")] BrowseLink),
}

impl CreditRun {
    pub fn join(mut head: Vec<Self>, tail: impl IntoIterator<Item = Option<Self>>) -> Vec<Self> {
        for run in tail.into_iter().flatten().filter(|r| !r.label().is_empty()) {
            if head.iter().any(|r| !r.label().is_empty()) {
                head.push(Self::Plain(" • ".into()));
            }
            head.push(run);
        }
        head
    }

    pub fn label(&self) -> &str {
        match self {
            Self::Plain(text) => text,
            Self::Link(link) => &link.title,
        }
    }

    pub fn link(&self) -> Option<&BrowseLink> {
        match self {
            Self::Link(link) => Some(link),
            Self::Plain(_) => None,
        }
    }
}

/// Only the artist field survives a restart. The other fields belong to the live row.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub(crate) struct Credits {
    #[serde(skip)]
    before: Vec<CreditRun>,
    #[serde(serialize_with = "Credits::save_artist")]
    pub artist: Box<[CreditRun]>,
    #[serde(skip)]
    after: Vec<CreditRun>,
}

pub(super) fn run_link(run: &Value) -> Option<BrowseLink> {
    let link = BrowseLink::from_endpoint(
        run.pointer("/navigationEndpoint/browseEndpoint")?,
        single_spaced(run["text"].as_str()?),
    )?;
    (valid_artist_id(&link.id) || valid_show_id(&link.id) || link.id.starts_with("MPRE"))
        .then_some(link)
}

pub(super) fn column_runs(column: &Value) -> Vec<CreditRun> {
    if let Some(label) = column["simpleText"].as_str() {
        return (!label.is_empty())
            .then(|| CreditRun::Plain(single_spaced(label)))
            .into_iter()
            .collect();
    }
    entries(&column["runs"])
        .filter_map(|run| {
            let label = run["text"].as_str().filter(|label| !label.is_empty())?;
            Some(
                run_link(run)
                    .map(CreditRun::Link)
                    .unwrap_or_else(|| CreditRun::Plain(single_spaced(label))),
            )
        })
        .collect()
}

fn saved_artist_link<'de, D: serde::Deserializer<'de>>(d: D) -> Result<BrowseLink, D::Error> {
    let link = BrowseLink::deserialize(d)?;
    link.validate().map_err(serde::de::Error::custom)?;
    if !(valid_artist_id(&link.id) || valid_show_id(&link.id)) || link.accent.is_some() {
        return Err(serde::de::Error::custom("invalid saved artist credit"));
    }
    Ok(link)
}

impl Credits {
    pub(crate) fn parse(columns: &[&Value], watch: bool) -> Self {
        use CreditRun::{Link, Plain};
        let mut fields = Vec::new();
        for column in columns {
            let mut field = Vec::new();
            let first = fields.len();
            let mut append = |text: &str, link: Option<BrowseLink>| {
                if let Some(link) = link {
                    field.push(Link(link));
                    return;
                }
                for (i, part) in text.split(" • ").enumerate() {
                    if i > 0 {
                        fields.push(std::mem::take(&mut field));
                    }
                    if !part.is_empty() {
                        field.push(Plain(part.into()));
                    }
                }
            };
            if let Some(text) = column["simpleText"].as_str() {
                append(&single_spaced(text), None);
            } else {
                for run in entries(&column["runs"]) {
                    if let Some(text) = run["text"].as_str() {
                        append(&single_spaced(text), run_link(run));
                    }
                }
            }
            if !field.is_empty() || fields.len() != first {
                fields.push(field);
            }
        }
        let mut artist = 0;
        if !watch {
            let has_creator = |field: &Vec<CreditRun>| {
                field
                    .iter()
                    .filter_map(CreditRun::link)
                    .any(|link| valid_artist_id(&link.id) || valid_show_id(&link.id))
            };
            let typed_row = matches!(fields.first().map(Vec::as_slice), Some([Plain(s)]) if s=="Song" || s=="Video");
            artist = fields
                .iter()
                .position(has_creator)
                .unwrap_or(usize::from(typed_row && fields.len() > 1));
        }
        let mut result = Self::default();
        for (i, field) in fields.into_iter().enumerate() {
            if i < artist {
                result.before.extend(field);
                result.before.push(Plain(" • ".into()));
            } else if i == artist
                && !field
                    .iter()
                    .filter_map(CreditRun::link)
                    .any(|l| l.id.starts_with("MPRE"))
            {
                result.artist = field.into_boxed_slice();
            } else {
                if i > artist {
                    result.after.push(Plain(" • ".into()));
                }
                result.after.extend(field);
            }
        }
        result
    }

    pub fn visible(&self) -> impl Iterator<Item = &CreditRun> {
        self.before.iter().chain(&self.artist).chain(&self.after)
    }

    pub(crate) fn parts(&self) -> (&[CreditRun], &[CreditRun], &[CreditRun]) {
        (&self.before, &self.artist, &self.after)
    }

    pub(crate) fn restore_parts(
        &mut self,
        before: Vec<CreditRun>,
        plain_artist: Option<String>,
        after: Vec<CreditRun>,
    ) {
        self.before = before;
        if self.artist.is_empty()
            && let Some(text) = plain_artist
            && !text.is_empty()
        {
            self.artist = Box::new([CreditRun::Plain(text)]);
        }
        self.after = after;
    }

    pub fn has_artist_link(&self) -> bool {
        self.artist.iter().any(|r| r.link().is_some())
    }

    pub fn artist_text(&self) -> String {
        self.artist.iter().map(CreditRun::label).collect()
    }

    fn save_artist<S: serde::Serializer>(artist: &[CreditRun], s: S) -> Result<S::Ok, S::Error> {
        // An empty list records that this field had no endpoints. The track already saves its label.
        if artist.iter().any(|r| r.link().is_some()) {
            artist.serialize(s)
        } else {
            (&[] as &[CreditRun]).serialize(s)
        }
    }

    pub fn enrich(&mut self, queue: &[CreditRun]) {
        // Equal credit text gives positions even when watch groups several artists in one run.
        fn positioned(runs: &[CreditRun]) -> impl Iterator<Item = (usize, &CreditRun)> {
            runs.iter().scan(0, |offset, run| {
                let start = *offset;
                *offset += run.label().len();
                Some((start, run))
            })
        }
        let mut candidates: Vec<_> = positioned(queue)
            .filter_map(|(i, r)| Some((i, r.link().filter(|l| valid_artist_id(&l.id))?)))
            .collect();
        if candidates.is_empty() {
            return;
        }
        if self.artist_text() != queue.iter().map(CreditRun::label).collect::<String>() {
            for (_, link) in candidates {
                if queue.iter().filter(|r| r.label() == link.title).count() != 1 {
                    continue;
                }
                let mut slots = self.artist.iter_mut().filter(|r| r.label() == link.title);
                if let (Some(slot @ CreditRun::Plain(_)), None) = (slots.next(), slots.next()) {
                    *slot = CreditRun::Link(link.clone());
                }
            }
            return;
        }
        // A known channel at a different equal-name slot contradicts queue order.
        let displaced: HashSet<_> = positioned(&self.artist)
            .filter_map(|(i, r)| {
                let link = r.link()?;
                (candidates
                    .iter()
                    .any(|(_, l)| l.id == link.id && l.title == link.title)
                    && !candidates.iter().any(|&(j, l)| i == j && l.id == link.id))
                .then_some(&link.title)
            })
            .collect();
        candidates.retain(|(_, l)| !displaced.contains(&l.title));
        let mut candidates = candidates.into_iter().peekable();
        let mut enriched = Vec::new();
        for (i, run) in positioned(&self.artist) {
            let mut used = 0;
            let end = i + run.label().len();
            while let Some((start, link)) = candidates.next_if(|(start, _)| *start < end) {
                let stop = start + link.title.len();
                if run.link().is_some() || start < i || stop > end {
                    continue;
                }
                if let Some(gap) = run.label().get(used..start - i).filter(|s| !s.is_empty()) {
                    enriched.push(CreditRun::Plain(gap.into()));
                }
                enriched.push(CreditRun::Link(link.clone()));
                used = stop - i;
            }
            if used == 0 {
                enriched.push(run.clone());
            } else if let Some(tail) = run.label().get(used..).filter(|s| !s.is_empty()) {
                enriched.push(CreditRun::Plain(tail.into()));
            }
        }
        self.artist = enriched.into_boxed_slice();
    }
}

impl TrackDetails {
    pub(crate) fn album_link(&self) -> Option<&BrowseLink> {
        self.links.iter().find(|link| link.id.starts_with("MPRE"))
    }
}

impl Track {
    pub(crate) fn artist_runs(&self) -> Vec<CreditRun> {
        if let Some(credits) = &self.details.credits {
            if credits.artist_text() == self.artist {
                return credits.artist.to_vec();
            }
            return vec![CreditRun::Plain(self.artist.clone())];
        }
        // Legacy saves lost field identity. Only restore a complete multi-artist list
        // whose ordered labels account for the entire artist field.
        self.legacy_artist_runs()
            .unwrap_or_else(|| vec![CreditRun::Plain(self.artist.clone())])
    }

    fn legacy_artist_runs(&self) -> Option<Vec<CreditRun>> {
        let mut rest = self.artist.as_str();
        let mut runs = Vec::new();
        let mut labels = HashSet::new();
        for link in self.details.links.iter().filter(|l| valid_artist_id(&l.id)) {
            link.validate().ok()?;
            if !labels.insert(&link.title) {
                return None;
            }
            if !runs.is_empty() {
                let join = [" & ", ", ", " feat. ", " and ", " x "]
                    .into_iter()
                    .find(|s| rest.starts_with(s))?;
                runs.push(CreditRun::Plain(join.into()));
                rest = rest.strip_prefix(join)?;
            }
            rest = rest.strip_prefix(&link.title)?;
            runs.push(CreditRun::Link(link.clone()));
        }
        (rest.is_empty() && labels.len() >= 2).then_some(runs)
    }

    pub(crate) fn album_run(&self, title: &str) -> CreditRun {
        if self.details.credits.is_some() {
            return self
                .details
                .album_link()
                .filter(|l| l.title == title && l.validate().is_ok())
                .cloned()
                .map(CreditRun::Link)
                .unwrap_or_else(|| CreditRun::Plain(title.into()));
        }
        let mut links = self
            .details
            .links
            .iter()
            .filter(|l| l.id.starts_with("MPRE") && l.title == title && l.validate().is_ok());
        match (links.next(), links.next()) {
            (Some(l), None) => CreditRun::Link(l.clone()),
            _ => CreditRun::Plain(title.into()),
        }
    }

    pub(crate) fn visible_runs(&self) -> Vec<CreditRun> {
        match &self.details.credits {
            Some(c) if self.details.byline.is_some() => {
                let runs: Vec<_> = c.visible().cloned().collect();
                if !runs.is_empty() {
                    return runs;
                }
                self.artist_runs()
            }
            _ => self.artist_runs(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{CreditRun, Credits, Track};
    use serde_json::json;

    #[test]
    fn visible_runs_falls_back_to_artist_runs_when_deserialized_credits_are_empty() {
        let mut track: Track = serde_json::from_value(json!({
            "id": "abcdefghijk",
            "title": "Song",
            "artist": "Unlinked Artist",
            "details": {
                "credits": []
            }
        }))
        .unwrap();
        track.details.byline = Some("Song • Unlinked Artist • 1M plays".into());
        assert_eq!(
            track.visible_runs(),
            vec![CreditRun::Plain("Unlinked Artist".into())]
        );

        let mut credits = Credits::default();
        credits.restore_parts(
            vec![CreditRun::Plain("Song • ".into())],
            Some("Unlinked Artist".into()),
            vec![CreditRun::Plain(" • 1M plays".into())],
        );
        track.details.credits = Some(credits);
        let text: String = track.visible_runs().iter().map(CreditRun::label).collect();
        assert_eq!(text, "Song • Unlinked Artist • 1M plays");
    }
}
