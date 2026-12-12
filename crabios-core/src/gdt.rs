/// Selectors shared by both payloads and the real-mode shim. The build script
/// embeds this same table in the F-segment for the mode switches.
pub static GDT: [u64; 6] = [
    0x0000_0000_0000_0000, // 0x00: null
    0x00CF_9A00_0000_FFFF, // 0x08: 32-bit flat code
    0x00CF_9200_0000_FFFF, // 0x10: flat data
    0x00AF_9A00_0000_FFFF, // 0x18: 64-bit code
    0x0000_9A0F_0000_FFFF, // 0x20: 16-bit code, base 0xF0000
    0x0000_9200_0000_FFFF, // 0x28: 16-bit data, base 0
];
