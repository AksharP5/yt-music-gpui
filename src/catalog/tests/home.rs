use super::*;
use crate::catalog::home::{chart_choices, home_choices};
use serde_json::{Value, json};

#[test]
fn home_background_uses_only_the_page_artwork() {
    let mut response = json!({
        "background":{"musicThumbnailRenderer":{"thumbnail":{"thumbnails":[{
            "url":"https://yt3.googleusercontent.com/home=w1440-h810-l90-rj",
            "width":1440,"height":810
        }]}}},
        "contents":[{"musicCarouselShelfRenderer":{"contents":[{"musicTwoRowItemRenderer":{
            "title":{"simpleText":"A playlist"},
            "navigationEndpoint":{"browseEndpoint":{"browseId":"VLplaylist"}},
            "thumbnail":{"musicThumbnailRenderer":{"thumbnail":{"thumbnails":[{
                "url":"https://yt3.googleusercontent.com/card=w226-h226-l90-rj","width":226,"height":226
            }]}}},
            "thumbnailOverlay":{"musicItemThumbnailOverlayRenderer":{"background":{
                "verticalGradient":{"gradientLayerColors":["2147483648","0","0"]}
            }}}
        }}]}}]
    });
    let page = parse_home(&response, "Home").unwrap();
    assert_eq!(
        page.background.as_deref(),
        Some("https://yt3.googleusercontent.com/home=w1440-h810-l90-rj")
    );
    assert_eq!(
        page.shelves[0].items[0].thumbnail(),
        Some("https://yt3.googleusercontent.com/card=w226-h226-l90-rj")
    );
    response.as_object_mut().unwrap().remove("background");
    assert!(parse_home(&response, "Home").unwrap().background.is_none());
}

fn home_filter_fixture(selected: bool) -> Value {
    let chip = |label, selected, params| {
        json!({"chipCloudChipRenderer":{
            "text":{"simpleText":label},"isSelected":selected,
            "navigationEndpoint":{"browseEndpoint":{"browseId":"FEmusic_home","params":params}},
            "onDeselectedCommand":{"browseEndpoint":{"browseId":"FEmusic_home","params":"all-filter"}}
        }})
    };
    json!({"contents":{"singleColumnBrowseResultsRenderer":{"tabs":[{"tabRenderer":{"content":{
        "sectionListRenderer":{"contents":[],"header":{"chipCloudRenderer":{"chips":[
            chip("Relax", selected, "relax-filter"), chip("Focus", false, "focus-filter")
        ]}}}
    }}}]}}})
}

fn chart_filter_fixture() -> Value {
    let option = |label, key, selected: bool| {
        let mut option = json!({"title":{"simpleText":label},"formItemEntityKey":key});
        if !selected {
            option["selectedCommand"] = json!({"commandExecutorCommand":{"commands":[
                {"musicCheckboxFormItemMutatedCommand":{"formItemEntityKey":key,"newCheckedState":true}},
                {"musicCheckboxFormItemMutatedCommand":{"formItemEntityKey":"us-choice","newCheckedState":false}},
                {"musicBrowseFormBinderCommand":{"formEntityKey":"country-form","browseEndpoint":{
                    "browseId":"FEmusic_charts","params":"issued-chart-params"
                }}}
            ]}});
        }
        json!({"musicMultiSelectMenuItemRenderer":option})
    };
    let state = |key, token, selected| {
        json!({"payload":{"musicFormBooleanChoice":{
            "id":key,"parentFormEntityKey":"country-form","opaqueToken":token,"selected":selected
        }}})
    };
    json!({
        "contents":{"singleColumnBrowseResultsRenderer":{"tabs":[{"tabRenderer":{"content":{
            "sectionListRenderer":{"contents":[{"musicShelfRenderer":{"subheaders":[{
                "musicSideAlignedItemRenderer":{"startItems":[{"musicSortFilterButtonRenderer":{
                    "title":{"simpleText":"Misleading display label"},"menu":{"musicMultiSelectMenuRenderer":{"options":[
                        option("United States","us-choice",true), option("Canada","ca-choice",false),
                        json!({"musicMenuItemDividerRenderer":{"hack":true}}),
                        option("Global","global-choice",false), option("United States","us-choice",true)
                    ]}}
                }}]}
            }]}}]}
        }}}]}},
        "frameworkUpdates":{"entityBatchUpdate":{"mutations":[
            {"payload":{"musicForm":{"id":"country-form","booleanChoiceEntityKeys":["us-choice","ca-choice","global-choice"]}}},
            state("us-choice","US",true), state("ca-choice","CA",false), state("global-choice","ZZ",false)
        ]}}
    })
}

#[test]
fn home_filters_use_service_selection_and_reset_actions() {
    let response = home_filter_fixture(true);
    let choices = home_choices(&response).unwrap();
    assert_eq!(
        choices
            .iter()
            .map(|choice| choice.label.as_str())
            .collect::<Vec<_>>(),
        // The web keeps the service's row as is, with no "All" chip.
        ["Relax", "Focus"]
    );
    assert!(choices[0].selected);
    // The selected chip deselects back to the unfiltered Home.
    assert_eq!(choices[0].target.params.as_deref(), Some("all-filter"));
    assert!(!choices[1].selected);
    assert_eq!(choices[1].target.params.as_deref(), Some("focus-filter"));
    assert!(choices.iter().all(|choice| choice.target.title == "Home"));
    let reset = home_choices(&home_filter_fixture(false)).unwrap();
    assert!(reset.iter().all(|choice| !choice.selected));
    assert_eq!(reset[0].target.params.as_deref(), Some("relax-filter"));
    let parsed = parse_page(&response, "Unscoped parser").unwrap();
    assert!(parsed.chips.is_empty() && parsed.countries.is_empty());

    let chips = "/contents/singleColumnBrowseResultsRenderer/tabs/0/tabRenderer/content/sectionListRenderer/header/chipCloudRenderer/chips";
    for (suffix, value) in [
        ("/0/chipCloudChipRenderer/onDeselectedCommand", Value::Null),
        (
            "/1/chipCloudChipRenderer/onDeselectedCommand/browseEndpoint/params",
            json!("conflicting-reset"),
        ),
        (
            "/1/chipCloudChipRenderer/navigationEndpoint/browseEndpoint/browseId",
            json!("FEmusic_radio_builder"),
        ),
        ("/1/chipCloudChipRenderer/isSelected", json!(true)),
    ] {
        let mut invalid = response.clone();
        *invalid.pointer_mut(&format!("{chips}{suffix}")).unwrap() = value;
        assert!(home_choices(&invalid).is_err());
    }
}

#[test]
fn chart_choices_bind_entities_commands_and_current_request_context() {
    let current = BrowseLink {
        params: Some("current-chart-params".into()),
        ..BrowseLink::new("FEmusic_charts", "Charts")
    };
    let response = chart_filter_fixture();
    let (choices, divider) = chart_choices(&response, &current).unwrap();
    assert_eq!(choices.len(), 3);
    assert_eq!(
        divider,
        Some(2),
        "The menu's divider follows the second country"
    );
    assert!(choices[0].selected);
    assert_eq!(choices[0].label, "United States");
    assert_eq!(choices[0].target.chart_country.as_deref(), Some("US"));
    assert_eq!(choices[0].target.params, current.params);
    let canada = &choices[1].target;
    assert_eq!(canada.title, "Charts");
    assert_eq!(
        canada.body().unwrap(),
        json!({"browseId":"FEmusic_charts","params":"issued-chart-params","formData":{"selectedValues":["CA"]}})
    );
    assert_ne!(canada, &choices[2].target);
    assert!(chart_choices(&response, canada).is_err());

    let option = "/contents/singleColumnBrowseResultsRenderer/tabs/0/tabRenderer/content/sectionListRenderer/contents/0/musicShelfRenderer/subheaders/0/musicSideAlignedItemRenderer/startItems/0/musicSortFilterButtonRenderer/menu/musicMultiSelectMenuRenderer/options";
    for (path, value) in [
        (format!("{option}/1/musicMultiSelectMenuItemRenderer/selectedCommand/commandExecutorCommand/commands/0/musicCheckboxFormItemMutatedCommand/formItemEntityKey"), json!("global-choice")),
        (format!("{option}/1/musicMultiSelectMenuItemRenderer/selectedCommand/commandExecutorCommand/commands/2/musicBrowseFormBinderCommand/formEntityKey"), json!("other-form")),
        (format!("{option}/1/musicMultiSelectMenuItemRenderer/selectedCommand/commandExecutorCommand/commands/2/musicBrowseFormBinderCommand/browseEndpoint/browseId"), json!("FEmusic_radio_builder")),
        ("/frameworkUpdates/entityBatchUpdate/mutations/2/payload/musicFormBooleanChoice/parentFormEntityKey".into(), json!("other-form")),
        ("/frameworkUpdates/entityBatchUpdate/mutations/2/payload/musicFormBooleanChoice/opaqueToken".into(), json!("../")),
    ] {
        let mut invalid = response.clone();
        *invalid.pointer_mut(&path).unwrap() = value;
        let (choices, _) = chart_choices(&invalid, &current).unwrap();
        assert!(choices.iter().all(|choice| choice.label != "Canada"));
    }
    let mut missing_action = response.clone();
    missing_action
        .pointer_mut(&format!("{option}/1/musicMultiSelectMenuItemRenderer"))
        .unwrap()
        .as_object_mut()
        .unwrap()
        .remove("selectedCommand");
    assert!(
        chart_choices(&missing_action, &current)
            .unwrap()
            .0
            .iter()
            .all(|choice| choice.label != "Canada")
    );
    let mut malformed_selected = response;
    for index in [0, 4] {
        malformed_selected
            .pointer_mut(&format!(
                "{option}/{index}/musicMultiSelectMenuItemRenderer"
            ))
            .unwrap()["selectedCommand"] = Value::Null;
    }
    assert!(chart_choices(&malformed_selected, &current).is_err());
}

#[test]
fn chart_form_values_are_narrowly_typed() {
    for id in ["FEmusic_home", "FEmusic_radio_builder"] {
        let target = BrowseLink {
            chart_country: Some("CA".into()),
            ..BrowseLink::new(id, "Not charts")
        };
        assert!(target.body().is_err());
    }
    for country in ["", "ca", "CAN", "C1", "../"] {
        let target = BrowseLink {
            chart_country: Some(country.into()),
            ..BrowseLink::new("FEmusic_charts", "Charts")
        };
        assert!(target.body().is_err());
    }
}

#[test]
fn chart_rows_keep_their_rank_and_movement() {
    use ChartMovement::{Down, Same, Up};
    let ranks = |shelf: &Shelf| {
        shelf
            .items
            .iter()
            .map(|item| {
                let rank = item.rank().expect("every chart row is ranked");
                (rank.position.clone(), rank.movement)
            })
            .collect::<Vec<_>>()
    };
    let charts = parse_page(&chart_fixture("charts"), "Charts").unwrap();
    let [albums, artists] = charts.shelves.as_slice() else {
        panic!("expected Top albums and Top artists");
    };
    assert_eq!(albums.title, "Top albums");
    assert!(
        albums
            .items
            .iter()
            .all(|item| matches!(item, Item::Collection(_)))
    );
    assert_eq!(
        ranks(albums),
        [
            ("1".into(), Some(Up)),
            ("2".into(), Some(Same)),
            ("3".into(), Some(Down))
        ]
    );
    assert_eq!(artists.title, "Top artists");
    assert_eq!(
        ranks(artists),
        [
            ("1".into(), Some(Same)),
            ("3".into(), Some(Up)),
            ("4".into(), Some(Down))
        ]
    );

    let playlist = parse_page(&chart_fixture("chart_playlist"), "Chart").unwrap();
    assert!(
        playlist.shelves[0]
            .items
            .iter()
            .all(|item| matches!(item, Item::Track(_)))
    );
    assert_eq!(
        ranks(&playlist.shelves[0]),
        [("1".into(), Some(Up)), ("7".into(), Some(Down))]
    );
    assert!(
        parse_item(&json!({"musicResponsiveListItemRenderer":{
            "flexColumns":[{"musicResponsiveListItemFlexColumnRenderer":{"text":{"runs":[{"text":"Unranked"}]}}}],
            "playlistItemData":{"videoId":"abcdefghijk"}
        }}))
        .unwrap()
        .rank()
        .is_none(),
        "Rows outside charts have no rank"
    );
}

#[test]
fn navigation_grids_preserve_parameter_identity_and_server_order() {
    let data = json!({"contents":{"sectionListRenderer":{"contents":[{
        "gridRenderer":{
            "header":{"gridHeaderRenderer":{"title":{"simpleText":"Moods & moments"}}},
            "items":[navigation("Chill", "first%3D%3D"), navigation("Commute", "second_-/+=")]
        }
    }]}}});
    let page = parse_page(&data, "Moods & genres").unwrap();
    assert_eq!(page.title, "Moods & genres");
    assert_eq!(page.shelves.len(), 1);
    assert_eq!(page.shelves[0].title, "Moods & moments");
    assert_eq!(
        page.shelves[0].layout,
        ShelfLayout::Grid,
        "Like the web, the service's grid wraps instead of scrolling sideways"
    );
    let [Item::Navigation(first), Item::Navigation(second)] = page.shelves[0].items.as_slice()
    else {
        panic!("expected two navigation links")
    };
    assert_eq!(first.id, second.id);
    assert_eq!(first.title, "Chill");
    assert_eq!(second.title, "Commute");
    assert_eq!(first.params.as_deref(), Some("first%3D%3D"));
    assert_eq!(second.params.as_deref(), Some("second_-/+="));
    let different_params = BrowseLink {
        title: first.title.clone(),
        ..second.clone()
    };
    assert_ne!(first, &different_params);
    assert!(page.tracks().is_empty());
    assert_eq!(page.shelves[0].items[0].subtitle(), "");
    assert_eq!(page.shelves[0].items[0].thumbnail(), None);
}

#[test]
fn malformed_navigation_is_not_actionable() {
    let valid = navigation("Chill", "filter%3D");
    for (path, value) in [
        ("/musicNavigationButtonRenderer/buttonText", Value::Null),
        (
            "/musicNavigationButtonRenderer/buttonText",
            json!({"simpleText":"  "}),
        ),
        ("/musicNavigationButtonRenderer/clickCommand", Value::Null),
        (
            "/musicNavigationButtonRenderer/clickCommand/browseEndpoint",
            json!({"url":"https://example.invalid"}),
        ),
        (
            "/musicNavigationButtonRenderer/clickCommand/browseEndpoint/browseId",
            json!("https://example.invalid"),
        ),
        (
            "/musicNavigationButtonRenderer/clickCommand/browseEndpoint/params",
            json!({"filter":"not a string"}),
        ),
        (
            "/musicNavigationButtonRenderer/clickCommand/browseEndpoint/params",
            json!("filter&other=value"),
        ),
        (
            "/musicNavigationButtonRenderer/clickCommand/browseEndpoint/params",
            json!("filter%3"),
        ),
    ] {
        let mut invalid = valid.clone();
        *invalid.pointer_mut(path).unwrap() = value;
        assert!(parse_item(&invalid).is_none());
    }
    let without_params = json!({"musicNavigationButtonRenderer":{
        "buttonText":{"simpleText":"New releases"},
        "clickCommand":{"browseEndpoint":{"browseId":"FEmusic_new_releases"}}
    }});
    assert!(
        matches!(parse_item(&without_params), Some(Item::Navigation(link)) if link.params.is_none())
    );

    let catalog = Catalog::new().unwrap();
    for link in [
        BrowseLink::new("https://example.invalid", "Invalid"),
        BrowseLink::new("A".repeat(257), "Invalid"),
        BrowseLink {
            params: Some("A".repeat(8193)),
            ..BrowseLink::new("FEmusic_home", "Invalid")
        },
        BrowseLink {
            params: Some("filter\nvalue".into()),
            ..BrowseLink::new("FEmusic_home", "Invalid")
        },
    ] {
        assert!(
            catalog
                .browse(&link)
                .unwrap_err()
                .to_string()
                .contains("invalid")
        );
    }
}
