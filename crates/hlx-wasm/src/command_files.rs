//! Files for the commands of a document, through functions of the page.

use js_sys::{Function, Uint8Array};
use wasm_bindgen::{JsCast, JsValue};

pub(crate) struct CommandFiles<'a> {
    pub(crate) read: &'a Function,
    pub(crate) write: &'a Function,
    pub(crate) remove: &'a Function,
    pub(crate) request: &'a Function,
}

impl hlx_shell::Files for CommandFiles<'_> {
    type Error = JsValue;

    fn read(&mut self, path: &str) -> Result<Option<Vec<u8>>, JsValue> {
        let value = self.read.call1(&JsValue::NULL, &path.into())?;
        let bytes = value.dyn_into::<Uint8Array>().ok();
        Ok(bytes.map(|bytes| bytes.to_vec()))
    }

    fn write(&mut self, path: &str, contents: &[u8]) -> Result<(), JsValue> {
        let contents = Uint8Array::from(contents);
        self.write.call2(&JsValue::NULL, &path.into(), &contents)?;
        Ok(())
    }

    fn remove(&mut self, path: &str) -> Result<(), JsValue> {
        self.remove.call1(&JsValue::NULL, &path.into())?;
        Ok(())
    }

    fn request(&mut self, result: &str, job: &str) -> Result<(), JsValue> {
        self.request
            .call2(&JsValue::NULL, &result.into(), &job.into())?;
        Ok(())
    }
}
