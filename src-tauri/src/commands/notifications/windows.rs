use tauri::AppHandle;
use windows::{
    core::{IInspectable, HSTRING},
    Data::Xml::Dom::XmlDocument,
    Foundation::TypedEventHandler,
    UI::Notifications::{ToastNotification, ToastNotificationManager},
};

use super::MessageTarget;
use crate::commands::notifications::message_open;

pub(super) async fn show(
    app: &AppHandle,
    target: MessageTarget,
    title: &str,
    body: &str,
) -> windows::core::Result<()> {
    let xml = XmlDocument::new()?;
    xml.LoadXml(&HSTRING::from(r#"<toast><visual><binding template="ToastGeneric"><text/><text/></binding></visual></toast>"#))?;
    let lines = xml.GetElementsByTagName(&HSTRING::from("text"))?;
    for (index, line) in [title, body].into_iter().enumerate() {
        lines
            .Item(index as u32)?
            .AppendChild(&xml.CreateTextNode(&HSTRING::from(line))?)?;
    }

    // Installed toasts can outlive the process. Windows opens the registered Pax URL
    // in either the running instance or a fresh launch from Notification Center.
    if !tauri::is_dev() {
        let root = xml.DocumentElement()?;
        root.SetAttribute(&HSTRING::from("activationType"), &HSTRING::from("protocol"))?;
        root.SetAttribute(
            &HSTRING::from("launch"),
            &HSTRING::from(target.toast_url().as_str()),
        )?;
    }
    let toast = ToastNotification::CreateToastNotification(&xml)?;
    let app_id = if tauri::is_dev() {
        // Match the notification plugin's fallback for an uninstalled executable.
        let app = app.clone();
        toast.Activated(&TypedEventHandler::<ToastNotification, IInspectable>::new(
            move |_, _| {
                message_open::open(&app, target.clone());
                Ok(())
            },
        ))?;
        r"{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}\WindowsPowerShell\v1.0\powershell.exe"
    } else {
        &app.config().identifier
    };
    ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(app_id))?.Show(&toast)
}
