use super::{
    browse::parse_page,
    json::{text, thumbnail},
    types::{BrowseChoice, BrowseLink, Page},
};
use anyhow::{Context, Result, ensure};
use serde_json::Value;
use std::collections::{HashMap, HashSet};

pub(crate) fn parse_home(data: &Value, title: &str) -> Result<Page> {
    let mut page = parse_page(data, title)?;
    page.background = thumbnail(&data["background"]);
    page.chips = home_choices(data)?;
    Ok(page)
}

pub(super) fn home_choices(data: &Value) -> Result<Vec<BrowseChoice>> {
    let Some(chips) = data.pointer("/contents/singleColumnBrowseResultsRenderer/tabs/0/tabRenderer/content/sectionListRenderer/header/chipCloudRenderer/chips").and_then(Value::as_array) else {
        return Ok(Vec::new());
    };
    let mut choices = Vec::new();
    let mut reset: Option<BrowseLink> = None;
    let mut selected_count = 0;
    for chip in chips
        .iter()
        .filter_map(|chip| chip.get("chipCloudChipRenderer"))
    {
        let label = text(&chip["text"]);
        ensure!(
            !label.trim().is_empty(),
            "YouTube Music returned an unreadable Home filter"
        );
        let selected = chip["isSelected"]
            .as_bool()
            .context("YouTube Music did not identify the selected Home filter")?;
        let target =
            BrowseLink::from_endpoint(&chip["navigationEndpoint"]["browseEndpoint"], "Home".into())
                .context("YouTube Music returned an invalid Home filter")?;
        let deselect = BrowseLink::from_endpoint(
            &chip["onDeselectedCommand"]["browseEndpoint"],
            "Home".into(),
        )
        .context("YouTube Music returned an invalid Home reset filter")?;
        ensure!(
            target.id == "FEmusic_home" && deselect.id == "FEmusic_home",
            "YouTube Music returned an invalid Home filter destination"
        );
        ensure!(
            reset.as_ref().is_none_or(|reset| reset == &deselect),
            "YouTube Music returned conflicting Home reset filters"
        );
        reset = Some(deselect.clone());
        selected_count += usize::from(selected);
        choices.push(BrowseChoice {
            label,
            selected,
            target: if selected { deselect } else { target },
        });
    }
    ensure!(
        selected_count <= 1,
        "YouTube Music returned conflicting selected Home filters"
    );
    Ok(choices)
}

pub(super) fn valid_chart_country(country: &str) -> bool {
    country.len() == 2 && country.bytes().all(|byte| byte.is_ascii_uppercase())
}

pub(super) fn chart_choices(
    data: &Value,
    current: &BrowseLink,
) -> Result<(Vec<BrowseChoice>, Option<usize>)> {
    let mutations = data
        .pointer("/frameworkUpdates/entityBatchUpdate/mutations")
        .and_then(Value::as_array)
        .context("YouTube Music did not return chart country state")?;
    let entities = |kind: &str| -> HashMap<&str, &Value> {
        mutations
            .iter()
            .filter_map(|mutation| {
                let entity = mutation["payload"].get(kind)?;
                Some((entity["id"].as_str()?, entity))
            })
            .collect()
    };
    let forms = entities("musicForm");
    let states = entities("musicFormBooleanChoice");
    let sections = data.pointer("/contents/singleColumnBrowseResultsRenderer/tabs/0/tabRenderer/content/sectionListRenderer/contents").and_then(Value::as_array)
        .context("YouTube Music did not return chart country choices")?;
    let options = sections
        .iter()
        .filter_map(|section| {
            section
                .pointer("/musicShelfRenderer/subheaders")
                .and_then(Value::as_array)
        })
        .flatten()
        .filter_map(|header| {
            header
                .pointer("/musicSideAlignedItemRenderer/startItems")
                .and_then(Value::as_array)
        })
        .flatten()
        .find_map(|item| {
            item.pointer("/musicSortFilterButtonRenderer/menu/musicMultiSelectMenuRenderer/options")
                .and_then(Value::as_array)
        })
        .context("YouTube Music did not return chart country choices")?;
    let mut choices = Vec::new();
    let mut countries = HashSet::new();
    let mut divider = None;
    for option in options {
        if option.get("musicMenuItemDividerRenderer").is_some() {
            divider = divider.or((!choices.is_empty()).then_some(choices.len()));
            continue;
        }
        let Some(option) = option.get("musicMultiSelectMenuItemRenderer") else {
            continue;
        };
        let parsed = (|| {
            let key = option["formItemEntityKey"].as_str()?;
            let state = states.get(key)?;
            let parent = state["parentFormEntityKey"].as_str()?;
            let form = forms.get(parent)?;
            if !form["booleanChoiceEntityKeys"]
                .as_array()?
                .iter()
                .any(|value| value.as_str() == Some(key))
            {
                return None;
            }
            let country = state["opaqueToken"].as_str()?;
            if !valid_chart_country(country) {
                return None;
            }
            let selected = state["selected"].as_bool()?;
            let label = text(&option["title"]);
            if label.trim().is_empty() {
                return None;
            }
            let mut target = match option.get("selectedCommand") {
                Some(command) => {
                    let commands = command
                        .pointer("/commandExecutorCommand/commands")?
                        .as_array()?;
                    let mut checked = commands
                        .iter()
                        .filter_map(|command| command.get("musicCheckboxFormItemMutatedCommand"))
                        .filter(|command| command["newCheckedState"] == true);
                    if checked.next()?["formItemEntityKey"].as_str() != Some(key)
                        || checked.next().is_some()
                    {
                        return None;
                    }
                    let mut binders = commands
                        .iter()
                        .filter_map(|command| command.get("musicBrowseFormBinderCommand"));
                    let binder = binders.next()?;
                    if binders.next().is_some() || binder["formEntityKey"].as_str() != Some(parent)
                    {
                        return None;
                    }
                    BrowseLink::from_endpoint(&binder["browseEndpoint"], "Charts".into())?
                }
                None if selected => BrowseLink {
                    title: "Charts".into(),
                    ..current.clone()
                },
                None => return None,
            };
            if target.id != "FEmusic_charts" {
                return None;
            }
            target.chart_country = Some(country.to_owned());
            target.validate().ok()?;
            Some(BrowseChoice {
                label,
                selected,
                target,
            })
        })();
        if let Some(choice) = parsed
            && countries.insert(choice.target.chart_country.clone())
        {
            choices.push(choice);
        }
    }
    let selected: Vec<_> = choices.iter().filter(|choice| choice.selected).collect();
    ensure!(
        selected.len() == 1,
        "YouTube Music did not identify one selected chart country"
    );
    ensure!(
        current
            .chart_country
            .as_ref()
            .is_none_or(|country| selected[0].target.chart_country.as_ref() == Some(country)),
        "YouTube Music did not return the requested chart country"
    );
    Ok((choices, divider))
}
