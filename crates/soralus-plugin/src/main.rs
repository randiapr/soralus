use soralus_plugin::Plugin;

fn main() {
    soralus_plugin::set_desktop_app_host(true);
    truce_standalone::run::<Plugin>();
}
