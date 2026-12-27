use std::net::UdpSocket;
use std::process::Command;

use crate::json::Json;

#[derive(Debug, Clone)]
pub struct NetEndpoint {
    pub kind: String,  // "wifi" | "hamachi" | "tailscale" | "vpn" | "lan"
    pub label: String, // Human-readable label
    pub ip: String,
    pub url: String,
}

impl NetEndpoint {
    pub fn to_json(&self) -> Json {
        Json::obj(vec![
            ("kind", Json::str(&self.kind)),
            ("label", Json::str(&self.label)),
            ("ip", Json::str(&self.ip)),
            ("url", Json::str(&self.url)),
        ])
    }
}

fn classify_ip(adapter_hint: &str) -> (&'static str, &'static str) {
    let hint = adapter_hint.to_lowercase();
    if hint.contains("hamachi") {
        return ("hamachi", "Hamachi VPN");
    }
    if hint.contains("tailscale") {
        return ("tailscale", "Tailscale VPN");
    }
    if hint.contains("zerotier")
        || hint.contains("radmin")
        || hint.contains("wireguard")
        || hint.contains("vpn")
        || hint.contains("tun")
    {
        return ("vpn", "VPN");
    }
    if hint.contains("wi-fi")
        || hint.contains("wifi")
        || hint.contains("wlan")
        || hint.contains("wireless")
    {
        return ("wifi", "Wi-Fi");
    }
    ("lan", "LAN")
}

fn is_usable_ipv4(ip: &str) -> bool {
    ip.parse::<std::net::Ipv4Addr>().is_ok_and(|ip| {
        !ip.is_loopback()
            && !ip.is_unspecified()
            && !ip.is_link_local()
            && !ip.is_multicast()
            && !ip.is_broadcast()
    })
}

/// Discovers all usable IPv4 addresses across Wi-Fi, LAN, Hamachi (25.x), Tailscale (100.64.x), and other VPNs.
pub fn discover_endpoints(port: u16) -> Vec<NetEndpoint> {
    let mut found: Vec<(String, String)> = Vec::new(); // (ip, adapter_hint)

    #[cfg(target_os = "windows")]
    {
        if let Ok(out) = Command::new("ipconfig").output() {
            let text = String::from_utf8_lossy(&out.stdout);
            let mut cur_adapter = String::new();
            for line in text.lines() {
                let trimmed = line.trim();
                if !line.starts_with(' ') && !line.starts_with('\t') && trimmed.ends_with(':') {
                    cur_adapter = trimmed.trim_end_matches(':').to_string();
                } else if let Some(idx) = trimmed.rfind(':') {
                    let key = trimmed[..idx].to_lowercase();
                    if key.contains("ipv4")
                        || key.contains("ip address")
                        || key.contains("ip-адрес")
                    {
                        let val = trimmed[idx + 1..]
                            .trim()
                            .split('(')
                            .next()
                            .unwrap_or("")
                            .trim()
                            .to_string();
                        if is_usable_ipv4(&val) && !found.iter().any(|(x, _)| x == &val) {
                            found.push((val, cur_adapter.clone()));
                        }
                    }
                }
            }
        }
    }

    #[cfg(not(target_os = "windows"))]
    {
        if let Ok(out) = Command::new("ip")
            .args(["-4", "-o", "addr", "show"])
            .output()
        {
            let text = String::from_utf8_lossy(&out.stdout);
            for line in text.lines() {
                let cols: Vec<&str> = line.split_whitespace().collect();
                if cols.len() >= 4 {
                    let iface = cols[1].to_string();
                    let ip = cols[3].split('/').next().unwrap_or("").to_string();
                    if is_usable_ipv4(&ip) && !found.iter().any(|(x, _)| x == &ip) {
                        found.push((ip, iface));
                    }
                }
            }
        }
    }

    // Fallback via default outbound route socket (sends no packets)
    if let Ok(sock) = UdpSocket::bind("0.0.0.0:0") {
        if sock.connect("8.8.8.8:80").is_ok() {
            if let Ok(local) = sock.local_addr() {
                let ip = local.ip().to_string();
                if is_usable_ipv4(&ip) && !found.iter().any(|(x, _)| x == &ip) {
                    found.insert(0, (ip, String::new()));
                }
            }
        }
    }

    let mut endpoints: Vec<NetEndpoint> = found
        .into_iter()
        .map(|(ip, hint)| {
            let (kind, label) = classify_ip(&hint);
            let url = format!("http://{}:{}", ip, port);
            NetEndpoint {
                kind: kind.into(),
                label: if hint.is_empty() {
                    label.into()
                } else {
                    format!("{} · {}", label, hint)
                },
                ip,
                url,
            }
        })
        .collect();

    // Sort priority: Wi-Fi first, then Hamachi, Tailscale, other VPN, LAN
    endpoints.sort_by_key(|e| match e.kind.as_str() {
        "wifi" => 0,
        "hamachi" => 1,
        "tailscale" => 2,
        "vpn" => 3,
        _ => 4,
    });
    endpoints
}

/* ==================== PURE-RUST ISO/IEC 18004 QR CODE (VERSIONS 1-5, ECC L) ==================== */

const GF_POLY: u16 = 0x11D;

fn gf_mul(mut a: u8, mut b: u8) -> u8 {
    let mut p: u8 = 0;
    for _ in 0..8 {
        if (b & 1) != 0 {
            p ^= a;
        }
        let hi = a & 0x80;
        a <<= 1;
        if hi != 0 {
            a ^= (GF_POLY & 0xFF) as u8;
        }
        b >>= 1;
    }
    p
}

fn rs_generator(degree: usize) -> Vec<u8> {
    let mut poly = vec![1u8];
    let mut root: u8 = 1;
    for _ in 0..degree {
        let mut next = vec![0u8; poly.len() + 1];
        for (i, &c) in poly.iter().enumerate() {
            next[i] ^= c;
            next[i + 1] ^= gf_mul(c, root);
        }
        poly = next;
        root = gf_mul(root, 2);
    }
    poly
}

fn rs_remainder(data: &[u8], ec_len: usize) -> Vec<u8> {
    let gen = rs_generator(ec_len);
    let mut rem = vec![0u8; ec_len];
    for &b in data {
        let factor = b ^ rem[0];
        rem.remove(0);
        rem.push(0);
        for i in 0..ec_len {
            rem[i] ^= gf_mul(gen[i + 1], factor);
        }
    }
    rem
}

pub fn qr_format_bits_l(mask: u8) -> u16 {
    let data = ((0b01u16) << 3) | (mask as u16 & 0b111);
    let mut rem = data << 10;
    for i in (0..5).rev() {
        if (rem & (1 << (i + 10))) != 0 {
            rem ^= 0x537 << i;
        }
    }
    ((data << 10) | rem) ^ 0x5412
}

/// Encodes up to 106 UTF-8 bytes into a valid QR matrix (Versions 1..=5, Error Correction Level L).
pub fn encode_qr_matrix(text: &str) -> Result<Vec<Vec<bool>>, String> {
    let bytes = text.as_bytes();
    // (version, size, data_codewords, ec_codewords, alignment_center)
    let specs: [(usize, usize, usize, usize, Option<usize>); 5] = [
        (1, 21, 19, 7, None),
        (2, 25, 34, 10, Some(18)),
        (3, 29, 55, 15, Some(22)),
        (4, 33, 80, 20, Some(26)),
        (5, 37, 108, 26, Some(30)),
    ];

    let Some(&(ver, size, data_cw, ec_cw, align_c)) = specs
        .iter()
        .find(|&&(_, _, dcw, _, _)| bytes.len() + 2 <= dcw)
    else {
        return Err("QR text too long (max 106 bytes)".into());
    };

    // Build bit stream: Byte mode (0100) + 8-bit length + payload + terminator + padding
    let mut bits: Vec<bool> = Vec::with_capacity(data_cw * 8);
    let push_bits = |bits: &mut Vec<bool>, val: u32, len: usize| {
        for i in (0..len).rev() {
            bits.push(((val >> i) & 1) != 0);
        }
    };
    push_bits(&mut bits, 0b0100, 4);
    push_bits(&mut bits, bytes.len() as u32, 8);
    for &b in bytes {
        push_bits(&mut bits, b as u32, 8);
    }
    let cap_bits = data_cw * 8;
    let term = (cap_bits - bits.len()).min(4);
    push_bits(&mut bits, 0, term);
    while bits.len() % 8 != 0 {
        bits.push(false);
    }
    let mut data: Vec<u8> = bits
        .chunks(8)
        .map(|ch| {
            let mut v = 0u8;
            for &b in ch {
                v = (v << 1) | if b { 1 } else { 0 };
            }
            v
        })
        .collect();
    let pad = [0xECu8, 0x11u8];
    let mut pi = 0;
    while data.len() < data_cw {
        data.push(pad[pi % 2]);
        pi += 1;
    }

    let ec = rs_remainder(&data, ec_cw);
    let mut all_cw = data;
    all_cw.extend_from_slice(&ec);

    // Prepare module & function-mask matrices
    let mut mat = vec![vec![false; size]; size];
    let mut is_fn = vec![vec![false; size]; size];

    let set_fn = |mat: &mut [Vec<bool>], is_fn: &mut [Vec<bool>], r: usize, c: usize, v: bool| {
        mat[r][c] = v;
        is_fn[r][c] = true;
    };

    // Finder patterns + separators
    let finders = [
        (0isize, 0isize),
        (0, (size - 7) as isize),
        ((size - 7) as isize, 0),
    ];
    for &(fr, fc) in &finders {
        for dr in -1..=7isize {
            for dc in -1..=7isize {
                let r = fr + dr;
                let c = fc + dc;
                if r < 0 || c < 0 || r >= size as isize || c >= size as isize {
                    continue;
                }
                let dark = (0..=6).contains(&dr)
                    && (0..=6).contains(&dc)
                    && (dr == 0
                        || dr == 6
                        || dc == 0
                        || dc == 6
                        || ((2..=4).contains(&dr) && (2..=4).contains(&dc)));
                set_fn(&mut mat, &mut is_fn, r as usize, c as usize, dark);
            }
        }
    }

    // Timing patterns
    for i in 8..(size - 8) {
        let dark = i % 2 == 0;
        set_fn(&mut mat, &mut is_fn, 6, i, dark);
        set_fn(&mut mat, &mut is_fn, i, 6, dark);
    }

    // Alignment pattern (Versions 2-5)
    if let Some(ac) = align_c {
        for dr in -2..=2isize {
            for dc in -2..=2isize {
                let r = (ac as isize + dr) as usize;
                let c = (ac as isize + dc) as usize;
                let dark = dr.abs().max(dc.abs()) != 1;
                set_fn(&mut mat, &mut is_fn, r, c, dark);
            }
        }
    }

    // Reserve format info strips + dark module
    for i in 0..9 {
        if i != 6 {
            is_fn[8][i] = true;
            is_fn[i][8] = true;
        }
    }
    for i in 0..8 {
        is_fn[8][size - 1 - i] = true;
        is_fn[size - 1 - i][8] = true;
    }
    set_fn(&mut mat, &mut is_fn, 4 * ver + 9, 8, true);

    // Place codeword bits in vertical 2-column zigzag
    let mut bit_idx = 0usize;
    let total_bits = all_cw.len() * 8;
    let mut right = (size - 1) as isize;
    let mut upward = true;
    while right >= 1 {
        if right == 6 {
            right -= 1;
        }
        for step in 0..size {
            let r = if upward { size - 1 - step } else { step };
            for dx in 0..2 {
                let c = (right - dx) as usize;
                if !is_fn[r][c] {
                    let bit = if bit_idx < total_bits {
                        ((all_cw[bit_idx / 8] >> (7 - (bit_idx % 8))) & 1) != 0
                    } else {
                        false
                    };
                    mat[r][c] = bit;
                    bit_idx += 1;
                }
            }
        }
        upward = !upward;
        right -= 2;
    }

    // Try all 8 masks and pick the lowest-penalty pattern
    let mut best_mat = mat.clone();
    let mut best_score = usize::MAX;
    for mask in 0u8..8 {
        let mut cand = mat.clone();
        for r in 0..size {
            for c in 0..size {
                if !is_fn[r][c] {
                    let flip = match mask {
                        0 => (r + c) % 2 == 0,
                        1 => r % 2 == 0,
                        2 => c % 3 == 0,
                        3 => (r + c) % 3 == 0,
                        4 => (r / 2 + c / 3) % 2 == 0,
                        5 => (r * c) % 2 + (r * c) % 3 == 0,
                        6 => ((r * c) % 2 + (r * c) % 3) % 2 == 0,
                        _ => ((r + c) % 2 + (r * c) % 3) % 2 == 0,
                    };
                    if flip {
                        cand[r][c] = !cand[r][c];
                    }
                }
            }
        }
        write_format(&mut cand, size, qr_format_bits_l(mask));
        let score = penalty_score(&cand);
        if score < best_score {
            best_score = score;
            best_mat = cand;
        }
    }

    Ok(best_mat)
}

fn write_format(mat: &mut [Vec<bool>], size: usize, fmt: u16) {
    let bit = |i: usize| ((fmt >> i) & 1) != 0;
    // Top-left around finder
    let coords1 = [
        (8, 0),
        (8, 1),
        (8, 2),
        (8, 3),
        (8, 4),
        (8, 5),
        (8, 7),
        (8, 8),
        (7, 8),
        (5, 8),
        (4, 8),
        (3, 8),
        (2, 8),
        (1, 8),
        (0, 8),
    ];
    for (idx, &(r, c)) in coords1.iter().enumerate() {
        mat[r][c] = bit(14 - idx);
    }
    // Bottom-left + Top-right
    for i in 0..7 {
        mat[size - 1 - i][8] = bit(14 - i);
    }
    for i in 0..8 {
        mat[8][size - 8 + i] = bit(7 - i);
    }
}

fn penalty_score(mat: &[Vec<bool>]) -> usize {
    let n = mat.len();
    let mut score = 0usize;
    for row in mat {
        let mut run = 1usize;
        for c in 1..n {
            if row[c] == row[c - 1] {
                run += 1;
            } else {
                if run >= 5 {
                    score += run - 2;
                }
                run = 1;
            }
        }
        if run >= 5 {
            score += run - 2;
        }
    }
    for c in 0..n {
        let mut run = 1usize;
        for r in 1..n {
            if mat[r][c] == mat[r - 1][c] {
                run += 1;
            } else {
                if run >= 5 {
                    score += run - 2;
                }
                run = 1;
            }
        }
        if run >= 5 {
            score += run - 2;
        }
    }
    for r in 0..(n - 1) {
        for c in 0..(n - 1) {
            let b = mat[r][c];
            if mat[r][c + 1] == b && mat[r + 1][c] == b && mat[r + 1][c + 1] == b {
                score += 3;
            }
        }
    }
    score
}

/// Renders a crisp quiet-zone SVG for any URL (100% offline, scans with any iOS/Android camera).
pub fn render_qr_svg(text: &str) -> Result<String, String> {
    let mat = encode_qr_matrix(text)?;
    let n = mat.len();
    let quiet = 4usize;
    let total = n + quiet * 2;
    let mut path = String::with_capacity(n * n * 4);
    for (r, row) in mat.iter().enumerate() {
        for (c, &dark) in row.iter().enumerate() {
            if dark {
                path.push_str(&format!("M{},{}h1v1h-1z", c + quiet, r + quiet));
            }
        }
    }
    Ok(format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 {0} {0}\" shape-rendering=\"crispEdges\">\
         <rect width=\"{0}\" height=\"{0}\" fill=\"#f5f0e8\"/>\
         <path d=\"{1}\" fill=\"#11100f\"/></svg>",
        total, path
    ))
}
