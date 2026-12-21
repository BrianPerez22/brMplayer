use brm_core::AppError;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use tokio::net::lookup_host;

pub fn is_private_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_private_v4(v4),
        IpAddr::V6(v6) => is_private_v6(v6),
    }
}

fn is_private_v4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    a == 0
        || a == 10
        || a == 127
        || (a == 100 && (64..=127).contains(&b))
        || (a == 169 && b == 254)
        || (a == 172 && (16..=31).contains(&b))
        || (a == 192 && b == 0 && c == 0)
        || (a == 192 && b == 168)
        || (a == 198 && (b == 18 || b == 19))
        || a >= 224
}

fn is_private_v6(ip: Ipv6Addr) -> bool {
    if let Some(mapped) = ip.to_ipv4_mapped() {
        return is_private_v4(mapped);
    }
    if ip.is_unspecified() || ip.is_loopback() || ip.is_multicast() {
        return true;
    }
    let seg0 = ip.segments()[0];
    (seg0 & 0xfe00) == 0xfc00 || (seg0 & 0xffc0) == 0xfe80
}

pub async fn assert_public_host(host: &str) -> Result<(), AppError> {
    let addrs = lookup_host((host, 443)).await.map_err(|_| {
        AppError::http(
            502,
            "dns_failed",
            "No se pudo resolver el servidor del enlace. Comprueba la conexión a Internet.",
        )
    })?;
    let mut seen = 0usize;
    for sock in addrs {
        seen += 1;
        if is_private_ip(sock.ip()) {
            return Err(AppError::unprocessable(
                "ip_not_allowed",
                "El enlace apunta a una dirección interna o no permitida.",
            ));
        }
    }
    if seen == 0 {
        return Err(AppError::unprocessable(
            "ip_not_allowed",
            "El enlace no devolvió direcciones públicas válidas.",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_private_and_metadata_ips() {
        assert!(is_private_ip("127.0.0.1".parse().unwrap()));
        assert!(is_private_ip("169.254.169.254".parse().unwrap()));
        assert!(is_private_ip("10.0.0.5".parse().unwrap()));
        assert!(is_private_ip("192.168.1.10".parse().unwrap()));
        assert!(is_private_ip("::1".parse().unwrap()));
        assert!(is_private_ip("::ffff:127.0.0.1".parse().unwrap()));
        assert!(!is_private_ip("1.1.1.1".parse().unwrap()));
        assert!(!is_private_ip("142.250.185.78".parse().unwrap()));
    }
}
