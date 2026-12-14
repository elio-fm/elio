mod custom;
mod goto;
mod layout;
mod open;
mod places;
mod portal;
mod preview;
mod tabs;
mod ui;

fn toml_string(value: &str) -> String {
    toml::Value::String(value.to_string()).to_string()
}
