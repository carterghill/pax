//! Best effort only. Some file managers ignore both GVfs and thumbnails.
use super::*;
use webkit2gtk::gio::{self, prelude::FileExt};

pub(super) fn apply(paths: &Launcher, cache: Option<PathBuf>) {
    let icon = paths.root.join("pax.png");
    if !fs::read(&icon).is_ok_and(|bytes| bytes == ICON) {
        let mut changes = Changes::default();
        if changes.write(&icon, ICON).is_err() {
            return;
        }
        changes.commit();
    }
    let file = gio::File::for_path(&paths.source);
    let _ = file.set_attribute_string(
        "metadata::custom-icon",
        &gio::File::for_path(icon).uri(),
        gio::FileQueryInfoFlags::NONE,
        None::<&gio::Cancellable>,
    );
    if let Some(cache) = cache {
        let _ = thumbnails(&paths.source, &file.uri(), &cache);
    }
}

fn thumbnails(source: &Path, uri: &str, cache: &Path) -> io::Result<()> {
    let mtime = fs::metadata(source)?.mtime().to_string();
    // The freedesktop thumbnail cache uses the MD5 of the canonical file URI.
    let mut key = glib::Checksum::new(glib::ChecksumType::Md5)
        .ok_or_else(|| io::Error::other("No thumbnail key"))?;
    key.update(uri.as_bytes());
    let name = format!(
        "{}.png",
        key.string()
            .ok_or_else(|| io::Error::other("No thumbnail key"))?
    );
    for (dir, png) in [
        (
            "normal",
            include_bytes!("../../icons/128x128.png").as_slice(),
        ),
        ("large", ICON),
    ] {
        let target = cache.join("thumbnails").join(dir).join(&name);
        if let Ok(bytes) = fs::read(&target) {
            let tag = format!("Thumb::MTime\0{mtime}");
            if bytes.windows(tag.len()).any(|w| w == tag.as_bytes()) {
                continue;
            }
        }
        let mut tmp = files::stage(&target)?;
        let mut reader = png::Decoder::new(png).read_info()?;
        let mut data = vec![0; reader.output_buffer_size()];
        let frame = reader.next_frame(&mut data)?;
        let mut encoder = png::Encoder::new(&mut tmp, frame.width, frame.height);
        encoder.set_color(frame.color_type);
        encoder.set_depth(frame.bit_depth);
        encoder.add_text_chunk("Thumb::URI".into(), uri.into())?;
        encoder.add_text_chunk("Thumb::MTime".into(), mtime.clone())?;
        encoder
            .write_header()?
            .write_image_data(&data[..frame.buffer_size()])?;
        tmp.persist(target)?;
    }
    Ok(())
}
