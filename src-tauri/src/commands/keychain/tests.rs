use std::sync::{Arc, Mutex};

use tauri::test::{mock_builder, mock_context, noop_assets};
use tauri::Manager;

use super::*;
use crate::commands::automations::actions::circleci::SecretItem;

struct Item(Mutex<Option<String>>);

impl SecretItem for Item {
    fn read(&self) -> Result<Option<String>, String> {
        Ok(self.0.lock().unwrap().clone())
    }

    fn write(&self, value: Option<&str>) -> Result<(), String> {
        *self.0.lock().unwrap() = value.map(String::from);
        Ok(())
    }
}

#[test]
fn automations_use_the_keys_the_interface_saves_and_a_fresh_read_asks_the_keychain() {
    let item = Arc::new(Item(Mutex::new(None)));
    let app = mock_builder()
        .manage(LinearKeys(SharedTokens::new(item.clone(), Vec::new())))
        .build(mock_context(noop_assets()))
        .unwrap();
    let keys = || app.state::<LinearKeys>();
    let automations = keys().reader();
    assert_eq!(keychain_get(keys(), false), Ok(None));

    keychain_set(keys(), "lin-new".into()).unwrap();
    assert_eq!(automations(), Ok(Some("lin-new".into())));

    item.write(None).unwrap();
    assert_eq!(keychain_get(keys(), false), Ok(Some("lin-new".into())));
    assert_eq!(keychain_get(keys(), true), Ok(None));
}
