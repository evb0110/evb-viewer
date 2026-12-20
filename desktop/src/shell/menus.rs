//! Window activation can leave the entire native menu unchanged. Compare with
//! the installed menu, including action payloads such as a recent file's path.
use gpui::{Menu, MenuItem, OwnedMenu, OwnedMenuItem};

pub(super) fn matches(current: &[OwnedMenu], next: &[Menu]) -> bool {
    current.len() == next.len() && current.iter().zip(next).all(|(a, b)| same_menu(a, b))
}

fn same_menu(a: &OwnedMenu, b: &Menu) -> bool {
    a.name == b.name
        && a.disabled == b.disabled
        && a.items.len() == b.items.len()
        && a.items.iter().zip(&b.items).all(|(a, b)| same_item(a, b))
}

fn same_item(a: &OwnedMenuItem, b: &MenuItem) -> bool {
    match (a, b) {
        (OwnedMenuItem::Separator, MenuItem::Separator) => true,
        (OwnedMenuItem::Submenu(a), MenuItem::Submenu(b)) => same_menu(a, b),
        (OwnedMenuItem::SystemMenu(a), MenuItem::SystemMenu(b)) => {
            a.name == b.name && a.menu_type == b.menu_type
        }
        (
            OwnedMenuItem::Action {
                name,
                action,
                os_action,
                checked,
                disabled,
            },
            MenuItem::Action {
                name: new_name,
                action: new_action,
                os_action: new_os_action,
                checked: new_checked,
                disabled: new_disabled,
            },
        ) => {
            name.as_str() == new_name.as_ref()
                && os_action == new_os_action
                && checked == new_checked
                && disabled == new_disabled
                && action.partial_eq(new_action.as_ref())
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace::actions::OpenRecent;

    fn file(label: &str, path: &str, disabled: bool) -> Menu {
        Menu::new(label.to_owned()).items([MenuItem::submenu(Menu::new("Recent").items([
            MenuItem::action("Book.pdf", OpenRecent { path: path.into() }).disabled(disabled),
        ]))])
    }

    #[test]
    fn unchanged_activation_is_a_noop_but_locale_target_and_availability_matter() {
        let current = [file("File", "a/Book.pdf", false).owned()];
        assert!(matches(&current, &[file("File", "a/Book.pdf", false)]));
        assert!(!matches(&current, &[file("Fichier", "a/Book.pdf", false)]));
        assert!(!matches(&current, &[file("File", "b/Book.pdf", false)]));
        assert!(!matches(&current, &[file("File", "a/Book.pdf", true)]));
        assert!(!matches(&current, &[Menu::new("File")]));
        assert!(!matches(&current, &[]));
    }
}
