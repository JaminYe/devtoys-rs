use devtoys_api::DetectedPayload;

/// Smart Detection paste target. Views implement this; the host never names a tool.
pub trait ToolView {
    fn ui(&mut self, ui: &mut egui::Ui);

    /// Text / path paste. Signature is stable; do not add parameters here.
    fn on_data_received(&mut self, payload: &str);

    /// Smart Detection dispatch. Default forwards `payload.value` so existing
    /// text tools keep working; non-empty `payload.bytes` go to
    /// [`Self::on_image_received`] instead of being treated as a file path.
    fn on_detected_data(&mut self, payload: &DetectedPayload) {
        if let Some(bytes) = payload.image_bytes() {
            self.on_image_received(bytes, payload.mime.as_deref());
            return;
        }
        self.on_data_received(&payload.value);
    }

    /// Binary clipboard/image paste. Default ignores the data.
    fn on_image_received(&mut self, bytes: &[u8], mime: Option<&str>) {
        let _ = (bytes, mime);
    }

    /// Dirty-only non-sensitive options export.
    ///
    /// Returning `None` on clean frames avoids rebuilding JSON; returning `Some(value)`
    /// consumes the dirty flag and asks the host to save `value` under this session's
    /// tool id. Stateless tools keep the default `None`.
    fn take_dirty_options(&mut self) -> Option<serde_json::Value> {
        None
    }

    /// Restore options previously stored under this tool's id.
    ///
    /// Missing or unknown fields must fall back to the view's documented defaults.
    /// Host calls this when creating a session; views must not open settings files.
    fn restore_options(&mut self, value: &serde_json::Value) {
        let _ = value;
    }
}

/// Opaque GUI session for one open tool. Host stores these by tool id.
pub type ToolHandle = Box<dyn ToolView>;
