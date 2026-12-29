//! The iLink CDN wire format requires AES-128 ECB / PKCS#7 and the plaintext MD5.
use super::*;
use aes::{
    Aes128,
    cipher::{BlockDecryptMut, BlockEncryptMut, KeyInit, block_padding::Pkcs7},
};
use md5::{Digest, Md5};

fn hex(x: &[u8]) -> String {
    x.iter().map(|b| format!("{b:02x}")).collect()
}
fn decode_hex(x: &[u8]) -> Result<[u8; 16]> {
    if x.len() != 32 || !x.iter().all(u8::is_ascii_hexdigit) {
        return Err(Error::Media);
    }
    let mut key = [0; 16];
    for (i, out) in key.iter_mut().enumerate() {
        let pair = std::str::from_utf8(&x[i * 2..i * 2 + 2]).map_err(|_| Error::Media)?;
        *out = u8::from_str_radix(pair, 16).map_err(|_| Error::Media)?;
    }
    Ok(key)
}
fn media_key(media: &Value, override_hex: &str) -> Result<Option<[u8; 16]>> {
    if !override_hex.is_empty() {
        return decode_hex(override_hex.as_bytes()).map(Some);
    }
    let encoded = field(media, "aes_key");
    if encoded.is_empty() {
        return Ok(None);
    }
    let raw = STANDARD
        .decode(encoded)
        .or_else(|_| base64::engine::general_purpose::STANDARD_NO_PAD.decode(encoded))
        .map_err(|_| Error::Media)?;
    if raw.len() == 16 {
        return Ok(Some(raw.try_into().map_err(|_| Error::Media)?));
    }
    decode_hex(&raw).map(Some)
}
impl Bot {
    pub async fn download(&self, media: &Value, override_hex: &str, max: usize) -> Result<Vec<u8>> {
        let key = media_key(media, override_hex)?;
        let target = match field(media, "full_url") {
            "" => {
                let param = field(media, "encrypt_query_param");
                if param.is_empty() {
                    return Err(Error::Media);
                }
                let mut u = url(&self.cdn, "download")?;
                u.query_pairs_mut()
                    .append_pair("encrypted_query_param", param);
                u
            }
            raw => Url::parse(raw).map_err(|_| Error::Media)?,
        };
        let r = self
            .service
            .http
            .client()
            .await?
            .get(target)
            .timeout(Duration::from_secs(60))
            .send()
            .await?;
        let encoded = crate::read(r, if max == 0 { 25 << 20 } else { max }).await?;
        if let Some(key) = key {
            ecb::Decryptor::<Aes128>::new(&key.into())
                .decrypt_padded_vec_mut::<Pkcs7>(&encoded)
                .map_err(|_| Error::Media)
        } else {
            Ok(encoded)
        }
    }
    pub async fn image(&self, peer: &str, bytes: &[u8]) -> Result<Value> {
        if bytes.is_empty() {
            return Err(Error::Media);
        }
        let mut key = [0; 16];
        let mut random = [0; 16];
        getrandom::fill(&mut key).map_err(|_| Error::Transport)?;
        getrandom::fill(&mut random).map_err(|_| Error::Transport)?;
        let (aes, file) = (hex(&key), hex(&random));
        let md5 = format!("{:x}", Md5::digest(bytes));
        let encoded =
            ecb::Encryptor::<Aes128>::new(&key.into()).encrypt_padded_vec_mut::<Pkcs7>(bytes);
        let upload=self.call("getuploadurl",json!({"filekey":file,"media_type":1,"to_user_id":peer,
            "rawsize":bytes.len(),"rawfilemd5":md5,"filesize":encoded.len(),"no_need_thumb":true,"aeskey":aes}),Duration::from_secs(15)).await?;
        let target = match field(&upload, "upload_full_url") {
            "" => {
                let param = field(&upload, "upload_param");
                if param.is_empty() {
                    return Err(Error::Media);
                }
                let mut u = url(&self.cdn, "upload")?;
                u.query_pairs_mut()
                    .append_pair("encrypted_query_param", param)
                    .append_pair("filekey", &file);
                u
            }
            raw => Url::parse(raw).map_err(|_| Error::Media)?,
        };
        let mut last = Error::Protocol;
        for _ in 0..3 {
            let sent = self
                .service
                .http
                .client()
                .await?
                .post(target.clone())
                .timeout(Duration::from_secs(60))
                .header("Content-Type", "application/octet-stream")
                .body(encoded.clone())
                .send()
                .await;
            let r = match sent {
                Ok(r) => r,
                Err(e) => {
                    last = e.into();
                    continue;
                }
            };
            if r.status().is_client_error() {
                return Err(Error::Http(r.status().as_u16()));
            }
            if r.status() != reqwest::StatusCode::OK {
                last = Error::Http(r.status().as_u16());
                continue;
            }
            let Some(header) = r
                .headers()
                .get("x-encrypted-param")
                .and_then(|x| x.to_str().ok())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            return Ok(
                json!({"type":2,"image_item":{"media":{"encrypt_query_param":header,"aes_key":STANDARD.encode(aes.as_bytes()),"encrypt_type":1},"mid_size":encoded.len()}}),
            );
        }
        Err(last)
    }
}
