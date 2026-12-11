//! SSRF egress 守卫（§6.1）：用户可配 base_url（LLM provider / MCP server）与
//! web_fetch 抓取统一过本守卫。原属 http-api（provider 探活），现下沉本 crate
//! 供服务端各域共用。两段防线：①字面量/解析结果的私网段拦截 ②DNS rebinding
//! 检查——域名解析出的**全部** A/AAAA 记录均为公网才放行（任一私网记录即拒绝）。
//! 注（审查 I3 勘误）：V1 的 DNS rebinding 防线即本函数的字面校验；"连接期二次
//! 解析复核（解析后按 IP 直连）"尚未实现，归后续版本——探测链路的跳转绕过由
//! probe client 的 redirect Policy::none() 封堵（providers.rs），web_fetch 由
//! 手动重定向逐跳门检封堵。
use std::net::{IpAddr, ToSocketAddrs};

/// URL/base_url → authority（剥 scheme 与 path/query/fragment；端口保留，交由
/// is_public_egress 的 strip_port 处理）。非 http(s) 前缀原样返回（下游解析
/// fail-closed 兜底）。审查 I2：不剥路径会把 "api.openai.com/v1" 整体当 host
/// 送去解析，解析失败被误判为拒绝。
pub fn url_host(url: &str) -> &str {
    let bare = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .unwrap_or(url);
    bare.split(['/', '?', '#']).next().unwrap_or(bare)
}

/// 判定 host（可为裸 IP、[IPv6]、host:port、域名）是否允许出站。
/// 解析失败一律 false（fail-closed）。
pub fn is_public_egress(host: &str) -> bool {
    let Some(bare) = strip_port(host) else {
        return false;
    };
    // 路径一：字面量 IP
    if let Ok(ip) = bare.parse::<IpAddr>() {
        return ip_is_public(ip);
    }
    if bare == "localhost" {
        return false;
    }
    // 路径二：域名——解析全部地址必须公网（DNS rebinding 防护；同步解析在调用方线程池执行）
    let Ok(addrs) = (bare.as_str(), 80).to_socket_addrs() else {
        return false;
    };
    let mut any = false;
    for a in addrs {
        any = true;
        if !ip_is_public(a.ip()) {
            return false;
        }
    }
    any // 空解析结果视为不可达，拒绝
}

/// 剥离 ":port" 与 IPv6 方括号；括号格式非法返回 None。
/// 冒号计数分派：单冒号且端口段全数字按 host:port 剥离（"host:"/"host:abc" 非法
/// fail-closed）；多冒号视为裸 IPv6 整体保留——否则 `2606:4700:4700::1111` 的尾段
/// 会被误当端口剥除，解析失败误判为拒绝。
fn strip_port(host: &str) -> Option<String> {
    if let Some(rest) = host.strip_prefix('[') {
        let end = rest.find(']')?;
        let inner = &rest[..end];
        let tail = &rest[end + 1..];
        let port_ok = tail.is_empty()
            || tail
                .strip_prefix(':')
                .is_some_and(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()));
        return port_ok.then(|| inner.to_string());
    }
    match host.rfind(':') {
        Some(pos) if host.matches(':').count() == 1 => {
            let port = &host[pos + 1..];
            let is_port = !port.is_empty() && port.chars().all(|c| c.is_ascii_digit());
            if is_port {
                Some(host[..pos].to_string())
            } else {
                None // "host:" / "host:abc" 非法
            }
        }
        // 裸 IPv6（多冒号）或无冒号裸主机：整体保留
        _ => Some(host.to_string()),
    }
}

/// 私网/保留段清单（RFC1918/CGNAT/环回/链路本地/组播/保留 + IPv6 对应段 + IPv4-mapped 展开）。
pub fn ip_is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4_is_public(v4.octets()),
        IpAddr::V6(v6) => {
            let seg = v6.segments();
            if is_v4_mapped(&seg) {
                let o = [
                    (seg[6] >> 8) as u8,
                    seg[6] as u8,
                    (seg[7] >> 8) as u8,
                    seg[7] as u8,
                ];
                return v4_is_public(o);
            }
            if v6.is_unspecified() || v6.is_loopback() || v6.is_multicast() {
                return false;
            }
            let unique_local = (seg[0] & 0xFE00) == 0xFC00; // fc00::/7 唯一本地
            let link_local = (seg[0] & 0xFFC0) == 0xFE80; // fe80::/10 链路本地
            let doc_reserved = seg[0] == 0x2001 && seg[1] == 0x0DB8; // 2001:db8::/32 文档保留
            !(unique_local || link_local || doc_reserved)
        }
    }
}

/// ::ffff:a.b.c.d（IPv4-mapped）展开判定：前 80 位为零 + 第 5 组 0xFFFF。
fn is_v4_mapped(seg: &[u16; 8]) -> bool {
    seg[..5].iter().all(|s| *s == 0) && seg[5] == 0xFFFF
}

fn v4_is_public(o: [u8; 4]) -> bool {
    let (a, b) = (o[0], o[1]);
    let private = a == 0 // 0.0.0.0/8
        || a == 10 // 10/8
        || a == 100 && (64..=127).contains(&b) // 100.64/10 CGNAT
        || a == 127 // 环回
        || a == 169 && b == 254 // 链路本地（含云元数据 169.254.169.254）
        || a == 172 && (16..=31).contains(&b) // 172.16/12
        || a == 192 && b == 0 // 192.0.0/24 与 192.0.2/24
        || a == 192 && b == 168 // 192.168/16
        || a == 198 && (b == 18 || b == 19) // 198.18/15 基准测试
        || a == 198 && b == 51 && o[2] == 100 // 198.51.100/24
        || a == 203 && b == 0 && o[2] == 113 // 203.0.113/24
        || a >= 224; // 组播 224/4 + 保留 240/4 + 255 广播
    !private
}
