use crate::models::ServerEntry;
use std::path::Path;

fn write_nbt_string(buf: &mut Vec<u8>, s: &str) {
    let bytes = s.as_bytes();
    buf.extend_from_slice(&(bytes.len() as u16).to_be_bytes());
    buf.extend_from_slice(bytes);
}

fn write_named_tag_header(buf: &mut Vec<u8>, tag_type: u8, name: &str) {
    buf.push(tag_type);
    write_nbt_string(buf, name);
}

/// Writes Minecraft's uncompressed NBT `servers.dat` if missing.
pub fn ensure_servers_dat(instance_dir: &Path, servers: &[ServerEntry]) -> std::io::Result<()> {
    let path = instance_dir.join("servers.dat");
    if path.exists() || servers.is_empty() {
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }

    let mut buf = Vec::new();
    // Root TAG_Compound("")
    write_named_tag_header(&mut buf, 10, "");
    // TAG_List("servers") of TAG_Compound (10)
    write_named_tag_header(&mut buf, 9, "servers");
    buf.push(10); // element type = TAG_Compound
    buf.extend_from_slice(&(servers.len() as i32).to_be_bytes());

    for srv in servers {
        // TAG_String("ip")
        write_named_tag_header(&mut buf, 8, "ip");
        write_nbt_string(&mut buf, &srv.ip);
        // TAG_String("name")
        write_named_tag_header(&mut buf, 8, "name");
        write_nbt_string(&mut buf, &srv.name);
        // TAG_Byte("acceptTextures") = 1
        write_named_tag_header(&mut buf, 1, "acceptTextures");
        buf.push(1);
        // TAG_End
        buf.push(0);
    }

    // Root TAG_End
    buf.push(0);
    std::fs::write(path, buf)
}
