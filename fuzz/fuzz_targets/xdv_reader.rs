#![no_main]

use hlx_backend_tex::XdvTranslator;
use hlx_scene::ResourceRegistry;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let mut translator = XdvTranslator::default();
    let mut resources = ResourceRegistry::new();
    let _ = translator.push_bytes(data, &mut resources, None);
});
