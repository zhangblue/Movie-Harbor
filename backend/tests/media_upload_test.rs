use axum::{
    Router,
    body::{Body, Bytes},
    extract::ConnectInfo,
    http::{Request, StatusCode},
    response::{IntoResponse, Response},
};
use http_body_util::BodyExt;
use image::{ExtendedColorType, ImageEncoder};
use movie_harbor_api::{
    app,
    config::Config,
    entities::{episode, media_asset, movie, season, series},
    media::{
        AttachmentTarget, ChunkSource, LocalMediaStorage, MediaError, MediaKind, StorageCapacity,
        StorageCapacityReader, StorageEvent, StorageHooks, UploadPolicy, replace_attachment,
        store_new_asset,
    },
};
use rustix::fd::BorrowedFd;
use sea_orm::{
    ActiveModelTrait, ConnectOptions, ConnectionTrait, Database, DatabaseBackend,
    DatabaseConnection, EntityTrait, IntoActiveModel, Set, Statement,
};
use sea_orm_migration::MigratorTrait;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::time::{Duration, SystemTime};
use std::{
    future::Future,
    path::{Path, PathBuf},
    pin::Pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};
use tower::ServiceExt;
use uuid::Uuid;

const PNG: &[u8] = &[
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x04, 0x00, 0x00, 0x00, 0xb5, 0x1c, 0x0c,
    0x02, 0x00, 0x00, 0x00, 0x0b, 0x49, 0x44, 0x41, 0x54, 0x78, 0xda, 0x63, 0x64, 0xf8, 0x0f, 0x00,
    0x01, 0x05, 0x01, 0x01, 0x27, 0x18, 0xe3, 0x66, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4e, 0x44,
    0xae, 0x42, 0x60, 0x82,
];

const HEVC_HVC1_MP4: &[u8] = include_bytes!("fixtures/hevc-hvc1.mp4");

/// 在图片上传测试准备阶段返回 JPEG 样本。
fn jpeg() -> &'static [u8] {
    static BYTES: std::sync::OnceLock<Vec<u8>> = std::sync::OnceLock::new();
    BYTES.get_or_init(|| {
        let mut bytes = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, 90)
            .write_image(&[24, 48, 96], 1, 1, ExtendedColorType::Rgb8)
            .unwrap();
        bytes
    })
}

/// 在测试准备阶段解码内嵌的媒体样本。
fn decode_base64(input: &str) -> Vec<u8> {
    let mut output = Vec::new();
    let mut accumulator = 0_u32;
    let mut bits = 0_u8;
    for byte in input.bytes().filter(|byte| !byte.is_ascii_whitespace()) {
        if byte == b'=' {
            break;
        }
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => panic!("invalid fixture base64"),
        };
        accumulator = (accumulator << 6) | u32::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            output.push((accumulator >> bits) as u8);
            accumulator &= (1_u32 << bits) - 1;
        }
    }
    output
}

/// 在 MP4 样本构造时编码指定类型及内容的 atom。
fn atom(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut result = Vec::with_capacity(payload.len() + 8);
    result.extend_from_slice(&u32::try_from(payload.len() + 8).unwrap().to_be_bytes());
    result.extend_from_slice(kind);
    result.extend_from_slice(payload);
    result
}

/// 在容器校验测试中构造不完整 MP4。
fn incomplete_mp4() -> Vec<u8> {
    let mut ftyp = b"isom\0\0\x02\0isommp42".to_vec();
    ftyp = atom(b"ftyp", &ftyp);
    let hdlr = atom(b"hdlr", b"\0\0\0\0\0\0\0\0vide\0\0\0\0");
    let mut sample_payload = vec![0; 78];
    sample_payload.extend(atom(b"avcC", &[1, 66, 0, 30, 0xff]));
    let sample = atom(b"avc1", &sample_payload);
    let mut stsd_payload = vec![0; 8];
    stsd_payload[7] = 1;
    stsd_payload.extend_from_slice(&sample);
    let stsd = atom(b"stsd", &stsd_payload);
    let mut stsz_payload = vec![0; 12];
    stsz_payload[7] = 1;
    stsz_payload[11] = 1;
    let stsz = atom(b"stsz", &stsz_payload);
    let mut stbl_payload = stsd;
    stbl_payload.extend_from_slice(&stsz);
    let stbl = atom(b"stbl", &stbl_payload);
    let minf = atom(b"minf", &stbl);
    let mut mdia_payload = hdlr;
    mdia_payload.extend_from_slice(&minf);
    let mdia = atom(b"mdia", &mdia_payload);
    let trak = atom(b"trak", &mdia);
    let moov = atom(b"moov", &trak);
    let mdat = atom(b"mdat", &[1]);
    ftyp.extend_from_slice(&moov);
    ftyp.extend_from_slice(&mdat);
    ftyp
}

/// 在上传测试准备阶段构造有效的最小 MP4。
fn valid_mp4() -> Vec<u8> {
    decode_base64(
        "AAAAIGZ0eXBpc29tAAACAGlzb21pc28yYXZjMW1wNDEAAAMObW9vdgAAAGxtdmhkAAAAAAAAAAAAAAAAAAAD6AAAACgAAQAAAQAAAAAAAAAAAAAAAAEAAAAAAAAAAAAAAAAAAAABAAAAAAAAAAAAAAAAAABAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAgAAAjl0cmFrAAAAXHRraGQAAAADAAAAAAAAAAAAAAABAAAAAAAAACgAAAAAAAAAAAAAAAAAAAAAAAEAAAAAAAAAAAAAAAAAAAABAAAAAAAAAAAAAAAAAABAAAAAABAAAAAQAAAAAAAkZWR0cwAAABxlbHN0AAAAAAAAAAEAAAAoAAAAAAABAAAAAAGxbWRpYQAAACBtZGhkAAAAAAAAAAAAAAAAAAAyAAAAAgBVxAAAAAAALWhkbHIAAAAAAAAAAHZpZGUAAAAAAAAAAAAAAABWaWRlb0hhbmRsZXIAAAABXG1pbmYAAAAUdm1oZAAAAAEAAAAAAAAAAAAAACRkaW5mAAAAHGRyZWYAAAAAAAAAAQAAAAx1cmwgAAAAAQAAARxzdGJsAAAAuHN0c2QAAAAAAAAAAQAAAKhhdmMxAAAAAAAAAAEAAAAAAAAAAAAAAAAAAAAAABAAEABIAAAASAAAAAAAAAABFExhdmM2My4xLjEwMSBsaWJ4MjY0AAAAAAAAAAAAAAAAGP//AAAALmF2Y0MBQsAK/+EAFmdCwArZHsBEAAADAAQAAAMAyDxImSABAAVoy4PLIAAAABBwYXNwAAAAAQAAAAEAAAAUYnRydAAAAAAAAfZYAAAAAAAAABhzdHRzAAAAAAAAAAEAAAABAAACAAAAABxzdHNjAAAAAAAAAAEAAAABAAAAAQAAAAEAAAAUc3RzegAAAAAAAAKDAAAAAQAAABRzdGNvAAAAAAAAAAEAAAM+AAAAYXVkdGEAAABZbWV0YQAAAAAAAAAhaGRscgAAAAAAAAAAbWRpcmFwcGwAAAAAAAAAAAAAAAAsaWxzdAAAACSpdG9vAAAAHGRhdGEAAAABAAAAAExhdmY2My4xLjEwMQAAAAhmcmVlAAACi21kYXQAAAJxBgX//23cRem95tlIt5Ys2CDZI+7veDI2NCAtIGNvcmUgMTY1IHIzMjIyIGIzNTYwNWEgLSBILjI2NC9NUEVHLTQgQVZDIGNvZGVjIC0gQ29weWxlZnQgMjAwMy0yMDI1IC0gaHR0cDovL3d3dy52aWRlb2xhbi5vcmcveDI2NC5odG1sIC0gb3B0aW9uczogY2FiYWM9MCByZWY9MyBkZWJsb2NrPTE6MDowIGFuYWx5c2U9MHgxOjB4MTExIG1lPWhleCBzdWJtZT03IHBzeT0xIHBzeV9yZD0xLjAwOjAuMDAgbWl4ZWRfcmVmPTEgbWVfcmFuZ2U9MTYgY2hyb21hX21lPTEgdHJlbGxpcz0xIDh4OGRjdD0wIGNxbT0wIGRlYWR6b25lPTIxLDExIGZhc3RfcHNraXA9MSBjaHJvbWFfcXBfb2Zmc2V0PS0yIHRocmVhZHM9MSBsb29rYWhlYWRfdGhyZWFkcz0xIHNsaWNlZF90aHJlYWRzPTAgbnI9MCBkZWNpbWF0ZT0xIGludGVybGFjZWQ9MCBibHVyYXlfY29tcGF0PTAgY29uc3RyYWluZWRfaW50cmE9MCBiZnJhbWVzPTAgd2VpZ2h0cD0wIGtleWludD0yNTAga2V5aW50X21pbj0yNSBzY2VuZWN1dD00MCBpbnRyYV9yZWZyZXNoPTAgcmNfbG9va2FoZWFkPTQwIHJjPWNyZiBtYnRyZWU9MSBjcmY9MjMuMCBxY29tcD0wLjYwIHFwbWluPTAgcXBtYXg9NjkgcXBzdGVwPTQgaXBfcmF0aW89MS40MCBhcT0xOjEuMDAAgAAAAApliIQK8mKAAKe+",
    )
}

/// 在兼容性测试中加载含 H.264 基线和 AAC 的 MP4 样本。
fn ffmpeg_baseline_h264_aac_mp4() -> Vec<u8> {
    decode_base64(
        "AAAAIGZ0eXBpc29tAAACAGlzb21pc28yYXZjMW1wNDEAAAAIZnJlZQAAB+htZGF03ABMYXZjNjMuMS4xMDEAAjCrXSlkLVN6mKkznqTTfW4lypU7tyfUIEGdgEQA+pfUcfBIgCSIIiMmPgY9ASAHHo8nBwEZIRiKCElqIsgkniIkl0FAt2wTyRSGk4AQ46vJmLszCShLoWfdT7FdnYZEwMCHnUNTDIhNdyCIBXcTAQYECxQfruSdjbd0dZoP337X8N+d+W0brbNOasu4tqnFsu4thOFbbr2U69lOO23btdyrXcqxuO4Xbtt17bdeynXtt27Xdu13btdx2u47G3Ks3Ks1qs1qs1q41q41qs1qs1qs01Zpn1+fX59fn1+fX59fn1+fX59fn1+fX59fn1+JKJKJKJKJKJKJKJKJKJKJKJKJKJKJKJKJKJKJckuXBTgpw5iiiiiiiiiiiiiiii4AAAJxBgX//23cRem95tlIt5Ys2CDZI+7veDI2NCAtIGNvcmUgMTY1IHIzMjIyIGIzNTYwNWEgLSBILjI2NC9NUEVHLTQgQVZDIGNvZGVjIC0gQ29weWxlZnQgMjAwMy0yMDI1IC0gaHR0cDovL3d3dy52aWRlb2xhbi5vcmcveDI2NC5odG1sIC0gb3B0aW9uczogY2FiYWM9MCByZWY9MyBkZWJsb2NrPTE6MDowIGFuYWx5c2U9MHgxOjB4MTExIG1lPWhleCBzdWJtZT03IHBzeT0xIHBzeV9yZD0xLjAwOjAuMDAgbWl4ZWRfcmVmPTEgbWVfcmFuZ2U9MTYgY2hyb21hX21lPTEgdHJlbGxpcz0xIDh4OGRjdD0wIGNxbT0wIGRlYWR6b25lPTIxLDExIGZhc3RfcHNraXA9MSBjaHJvbWFfcXBfb2Zmc2V0PS0yIHRocmVhZHM9MiBsb29rYWhlYWRfdGhyZWFkcz0xIHNsaWNlZF90aHJlYWRzPTAgbnI9MCBkZWNpbWF0ZT0xIGludGVybGFjZWQ9MCBibHVyYXlfY29tcGF0PTAgY29uc3RyYWluZWRfaW50cmE9MCBiZnJhbWVzPTAgd2VpZ2h0cD0wIGtleWludD0yNTAga2V5aW50X21pbj0yNSBzY2VuZWN1dD00MCBpbnRyYV9yZWZyZXNoPTAgcmNfbG9va2FoZWFkPTQwIHJjPWNyZiBtYnRyZWU9MSBjcmY9MjMuMCBxY29tcD0wLjYwIHFwbWluPTAgcXBtYXg9NjkgcXBzdGVwPTQgaXBfcmF0aW89MS40MCBhcT0xOjEuMDAAgAAAABZliIQL8mKAAKvMnJyddddddddddddeAQqa2tNN4sxGI8WYqUVdTan/1/z7S3vq71fFf/X/y/WyTi9Z/X/+L/v+NDWrmv+n/7f+X6rXq9ZBmL8C379oeZ2dnQZu8liX/1Q4fvveM9i/VIyIbQvhVPiw7SflUZUlhvHCl6a2dYWP5fy168z+X8tes/l/KWuYfy+H8teuY/lHDrmHw+Hwl45ykYxMAPnids+vYjaQkeORx6h/QP5pVSLvcetttrVcV+1nVNJ5947JRImWkRSygwMDA0qgaUGBpVODAyIGBjcuLgwMDAw6gpTg1AkDA0UB7dWlpvq0oYmC+Jg9q8R6KxgPbKEt5RRfRtTA14deHErwMDEgYGHcAQD2LdBSLsGCgtC/48p665zv8/r9+JvjVVUlwC1xa4klP/LurEjcxDDJjxaFpgqVK0nUTujLEoyxJM7uRvh7pD3jisV7BmFcxW1bVtT1upw2WWWWZpJhUqqqqminBRZZZ9z/Hx8D399AyfGYe/voGQZqMcZmmkfDCR3DLo2u4Ke8jVWZa6dQL1lTgAAAAAZBmjgX4RgA5DYZFlhlB0MB06h0hi0KheOfPvXGuvH/+n8f/yNUu8vRvT/yhnnvvXMvvgHhgzoM0iCg0VcfrZe7G2dAE/bXQS8A6P1BkurPx0Hf4ueRo2L5J5i3oz1+LTiFtFWldcFkoB+3oU+J3E/XvGFRunta/qh2W1PRFIKCQambrPSsc8wSnScx6IvUlj6gJXTxiKgZAYo2DtmSfiBNdcJfo8BzPCODU84WlVMLW/I/pOLDA5My4KFwvgEEVi5sVBagQ6QR6EQs58uZPE/+n3/79TddVVXU3H1pLq51FS9dzQzHmOe4unLiG4PtmTAesfUPyGtPC53Nk8RMyycWYTqXmOJymDvrIAO8MUihC5QIRm2YSMSY0E1tJtaTWkmo2Bi1XSmkO4O1OyMUii5j0n3H2vxfo+Lr3JGFOWxPH99Hy8v7eXy5QFnZ4+PjmoXZZZZQhrnnnmolF2Qe2gAAAxGHn12SkJpRTptQRu20BWgVkYGmvAAAAAZBmlQFeEYBDpuyzTRDxfjoPg+f/h/34nDVtOP0//s/7ffz1ABc1QhjqdwMHSerrfXl4Gr2YzXB7grZCiOzBeqboHqkJ8W6By/y/lrmfy/lr1n8v5a9euYTAa5gJgATlMA1TQ4iKhEoQiM7IkKOVF0GEX93OK/L3AbnurJo8v+KXcLn18q2r6eoAeBEfribKtybs/GRoRBBICFYyiICKqsdPaTyJMNJ24CViEQBrgB08dGgiV1xDqP7z09rcUYUYoZytpwKa9o9h6SxPYO4qPKLFLKBTTKidEcyTo7IsgYVSpQFAAMbI6fQCwSyptiEfTyAaepjt5Fzqet3/8PpvR/J+F4YBvy0M8tDXy9T+N2fm++7HtPfcAEYgbRwAAAFpG1vb3YAAABsbXZoZAAAAAAAAAAAAAAAAAAArEQAABSsAAEAAAEAAAAAAAAAAAAAAAABAAAAAAAAAAAAAAAAAAAAAQAAAAAAAAAAAAAAAAAAQAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAMAAAJidHJhawAAAFx0a2hkAAAAAwAAAAAAAAAAAAAAAQAAAAAAABSsAAAAAAAAAAAAAAAAAAAAAAABAAAAAAAAAAAAAAAAAAAAAQAAAAAAAAAAAAAAAAAAQAAAAABAAAAAQAAAAAAAJGVkdHMAAAAcZWxzdAAAAAAAAAABAAAUrAAAAAAAAQAAAAAB2m1kaWEAAAAgbWRoZAAAAAAAAAAAAAAAAAAAMgAAAAYAVcQAAAAAAC1oZGxyAAAAAAAAAAB2aWRlAAAAAAAAAAAAAAAAVmlkZW9IYW5kbGVyAAAAAYVtaW5mAAAAFHZtaGQAAAABAAAAAAAAAAAAAAAkZGluZgAAABxkcmVmAAAAAAAAAAEAAAAMdXJsIAAAAAEAAAFFc3RibAAAALlzdHNkAAAAAAAAAAEAAACpYXZjMQAAAAAAAAABAAAAAAAAAAAAAAAAAAAAAABAAEAASAAAAEgAAAAAAAAAARRMYXZjNjMuMS4xMDEgbGlieDI2NAAAAAAAAAAAAAAAABj//wAAAC9hdmNDAULACv/hABdnQsAK2QQmwEQAAAMABAAAAwDIPEiZIAEABWjLg8sgAAAAEHBhc3AAAAABAAAAAQAAABRidHJ0AAAAAAAAr8gAAAAAAAAAGHN0dHMAAAAAAAAAAQAAAAMAAAIAAAAAFHN0c3MAAAAAAAAAAQAAAAEAAAAcc3RzYwAAAAAAAAABAAAAAQAAAAEAAAABAAAAIHN0c3oAAAAAAAAAAAAAAAMAAAKPAAAACgAAAAoAAAAcc3RjbwAAAAAAAAADAAABXgAABXcAAAbxAAACbXRyYWsAAABcdGtoZAAAAAMAAAAAAAAAAAAAAAIAAAAAAAAUrAAAAAAAAAAAAAAAAQEAAAAAAQAAAAAAAAAAAAAAAAAAAAEAAAAAAAAAAAAAAAAAAEAAAAAAAAAAAAAAAAAAACRlZHRzAAAAHGVsc3QAAAAAAAAAAQAAFKwAAAQAAAEAAAAAAeVtZGlhAAAAIG1kaGQAAAAAAAAAAAAAAAAAAKxEAAAYrFXEAAAAAAAtaGRscgAAAAAAAAAAc291bgAAAAAAAAAAAAAAAFNvdW5kSGFuZGxlcgAAAAGQbWluZgAAABBzbWhkAAAAAAAAAAAAAAAkZGluZgAAABxkcmVmAAAAAAAAAAEAAAAMdXJsIAAAAAEAAAFUc3RibAAAAH5zdHNkAAAAAAAAAAEAAABubXA0YQAAAAAAAAABAAAAAAAAAAAAAQAQAAAAAKxEAAAAAAA2ZXNkcwAAAAADgICAJQACAASAgIAXQBUAAAAAASSZAAEkmQWAgIAFEghW5QAGgICAAQIAAAAUYnRydAAAAAAAASSZAAEkmQAAACBzdHRzAAAAAAAAAAIAAAAGAAAEAAAAAAEAAACsAAAAKHN0c2MAAAAAAAAAAgAAAAEAAAABAAAAAQAAAAIAAAACAAAAAQAAADBzdHN6AAAAAAAAAAAAAAAHAAABLgAAAP8AAACLAAAAtgAAALoAAAEQAAAABQAAACBzdGNvAAAAAAAAAAQAAAAwAAAD7QAABYEAAAb7AAAAGnNncGQBAAAAcm9sbAAAAAIAAAAB//8AAAAcc2JncAAAAAByb2xsAAAAAQAAAAcAAAABAAAAYXVkdGEAAABZbWV0YQAAAAAAAAAhaGRscgAAAAAAAAAAbWRpcmFwcGwAAAAAAAAAAAAAAAAsaWxzdAAAACSpdG9vAAAAHGRhdGEAAAABAAAAAExhdmY2My4xLjEwMQ==",
    )
}

/// 在校验测试中构造损坏的 H.264 高级配置样本。
fn corrupt_ffmpeg_high_h264_mp4_fixture() -> Vec<u8> {
    decode_base64(
        "AAAAIGZ0eXBpc29tAAACAGlzb21pc28yYXZjMW1wNDEAAAAIZnJlZQAAAvhtZGF0AAACrgYF//+q3EXpvebZSLeWLNgg2SPu73gyNjQgLSBjb3JlIDE2NSByMzIyMiBiMzU2MDVhIC0gSC4yNjQvTVBFRy00IEFWQyBjb2RlYyAtIENvcHlyaWdodCAyMDAzLTIwMjUgLSBodHRwOi8vd3d3LnZpZGVvbGFuLm9yZy94MjY0Lmh0bWwgLSBvcHRpb25zOiBjYWJhYz0xIHJlZj0zIGRlYmxvY2s9MTowOjAgYW5hbHlzZT0weDM6MHgxMTMgbWU9aGV4IHN1Ym1lPTcgcHN5PTEgcHN5X3JkPTEuMDA6MC4wMCBtaXhlZF9yZWY9MSBtZV9yYW5nZT0xNiBjaHJvbWFfbWU9MSB0cmVsbGlzPTEgOHg4ZGN0PTEgY3FtPTAgZGVhZHpvbmU9MjEsMTEgZmFzdF9wc2tpcD0xIGNocm9tYV9xcF9vZmZzZXQ9LTIgdGhyZWFkcz0yIGxvb2thaGVhZF90aHJlYWRzPTEgc2xpY2VkX3RocmVhZHM9MCBucj0wIGRlY2ltYXRlPTEgaW50ZXJsYWNlZD0wIGJsdXJheV9jb21wYXQ9MCBjb25zdHJhaW5lZF9pbnRyYT0wIGJmcmFtZXM9MyBiX3B5cmFtaWQ9MiBiX2FkYXB0PTEgYl9iaWFzPTAgZGlyZWN0PTEgd2VpZ2h0Yj0xIG9wZW5fZ29wPTAgd2VpZ2h0cD0yIGtleWludD0yNTAga2V5aW50X21pbj0yNSBzY2VuZWN1dD00MCBpbnRyYV9yZWZyZXNoPTAgcmNfbG9va2FoZWFkPTQwIHJjPWNyZiBtYnRyZWU9MSBjcmY9MjMuMCBxY29tcD0wLjYwIHFwbWluPTAgcXBtYXg9NjkgcXBzdGVwPTQgaXBfcmF0aW89MS40MCBhcT0xOjEuMDAAgAAAACBliIQAM//+9uy+BTYUyFCXESzFpn795EDZFSCHBzHEQQAAAApBmiJsQr/+OI3AAAAAgBnkF5Cv8MOQAAA3Vtb292AAAAbG12aGQAAAAAAAAAAAAAAAAAAAPoAAAAeAABAAABAAAAAAAAAAAAAAAAAQAAAAAAAAAAAAAAAAAAAAEAAAAAAAAAAAAAAAAAAEAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAACAAAChHRyYWsAAABcdGtoZAAAAAMAAAAAAAAAAAAAAAEAAAAAAAAAeAAAAAAAAAAAAAAAAAAAAAABAAAAAAAAAAAAAAAAAAAAAQAAAAAAAAAAAAAAAAAAQAAAAABAAAAAQAAAAAAAJGVkdHMAAAAcZWxzdAAAAAAAAAABAAAAeAAABAAAAQAAAAACAG1kaWEAAAAgbWRoZAAAAAAAAAAAAAAAAAAAMgAAAAYAVcQAAAAAAC1oZGxyAAAAAAAAAAB2aWRlAAAAAAAAAAAAAAAAVmlkZW9IYW5kbGVyAAAAAattaW5mAAAAFHZtaGQAAAABAAAAAAAAAAAAAAAkZGluZgAAABxkcmVmAAAAAAAAAAEAAAAMdXJsIAAAAAEAAAFrc3RibAAAAL9zdHNkAAAAAAAAAAEAAACvYXZjMQAAAAAAAAABAAAAAAAAAAAAAAAAAAAAAABAAEAASAAAAEgAAAAAAAAAARRMYXZjNjMuMS4xMDEgbGlieDI2NAAAAAAAAAAAAAAAABj//wAAADVhdmNDAWQACv/hABhnZAAKrNlEJsBEAAADAAQAAAMAyDxIllgBAAZo6+PLI8D9+PgAAAAAEHBhc3AAAAABAAAAAQAAABRidHJ0AAAAAAAAw9UAAAAAAAAAGHN0dHMAAAAAAAAAAQAAAAMAAAIAAAAAFHN0c3MAAAAAAAAAAQAAAAEAAAAoY3R0cwAAAAAAAAADAAAAAQAABAAAAAABAAAGAAAAAAEAAAIAAAAcc3RzYwAAAAAAAAABAAAAAQAAAAMAAAABAAAAIHN0c3oAAAAAAAAAAAAAAAMAAALWAAAADgAAAAwAAAAUc3RjbwAAAAAAAAABAAAAMAAAAGF1ZHRhAAAAWW1ldGEAAAAAAAAAIWhkbHIAAAAAAAAAAG1kaXJhcHBsAAAAAAAAAAAAAAAALGlsc3QAAAAkqXRvbwAAABxkYXRhAAAAAQAAAABMYXZmNjMuMS4xMDE=",
    )
}

/// 在兼容性测试中加载 H.264 高级配置 MP4 样本。
fn ffmpeg_high_h264_mp4() -> Vec<u8> {
    decode_base64(concat!(
        "AAAAIGZ0eXBpc29tAAACAGlzb21pc28yYXZjMW1wNDEAAAAIZnJlZQAAAvhtZGF0AAACrgYF//+q3EXpvebZSLeWLNgg2SPu73gy",
        "NjQgLSBjb3JlIDE2NSByMzIyMiBiMzU2MDVhIC0gSC4yNjQvTVBFRy00IEFWQyBjb2RlYyAtIENvcHlsZWZ0IDIwMDMtMjAyNSAt",
        "IGh0dHA6Ly93d3cudmlkZW9sYW4ub3JnL3gyNjQuaHRtbCAtIG9wdGlvbnM6IGNhYmFjPTEgcmVmPTMgZGVibG9jaz0xOjA6MCBh",
        "bmFseXNlPTB4MzoweDExMyBtZT1oZXggc3VibWU9NyBwc3k9MSBwc3lfcmQ9MS4wMDowLjAwIG1peGVkX3JlZj0xIG1lX3Jhbmdl",
        "PTE2IGNocm9tYV9tZT0xIHRyZWxsaXM9MSA4eDhkY3Q9MSBjcW09MCBkZWFkem9uZT0yMSwxMSBmYXN0X3Bza2lwPTEgY2hyb21h",
        "X3FwX29mZnNldD0tMiB0aHJlYWRzPTIgbG9va2FoZWFkX3RocmVhZHM9MSBzbGljZWRfdGhyZWFkcz0wIG5yPTAgZGVjaW1hdGU9",
        "MSBpbnRlcmxhY2VkPTAgYmx1cmF5X2NvbXBhdD0wIGNvbnN0cmFpbmVkX2ludHJhPTAgYmZyYW1lcz0zIGJfcHlyYW1pZD0yIGJf",
        "YWRhcHQ9MSBiX2JpYXM9MCBkaXJlY3Q9MSB3ZWlnaHRiPTEgb3Blbl9nb3A9MCB3ZWlnaHRwPTIga2V5aW50PTI1MCBrZXlpbnRf",
        "bWluPTI1IHNjZW5lY3V0PTQwIGludHJhX3JlZnJlc2g9MCByY19sb29rYWhlYWQ9NDAgcmM9Y3JmIG1idHJlZT0xIGNyZj0yMy4w",
        "IHFjb21wPTAuNjAgcXBtaW49MCBxcG1heD02OSBxcHN0ZXA9NCBpcF9yYXRpbz0xLjQwIGFxPTE6MS4wMACAAAAAIGWIhAAz//72",
        "7L4FNhTIUJcRLMWmfv3kQNkVIIcHMcRBAAAACkGaImxCv/44jcAAAAAIAZ5BeQr/DDkAAANdbW9vdgAAAGxtdmhkAAAAAAAAAAAA",
        "AAAAAAAD6AAAAHgAAQAAAQAAAAAAAAAAAAAAAAEAAAAAAAAAAAAAAAAAAAABAAAAAAAAAAAAAAAAAABAAAAAAAAAAAAAAAAAAAAA",
        "AAAAAAAAAAAAAAAAAAAAAgAAAoh0cmFrAAAAXHRraGQAAAADAAAAAAAAAAAAAAABAAAAAAAAAHgAAAAAAAAAAAAAAAAAAAAAAAEA",
        "AAAAAAAAAAAAAAAAAAABAAAAAAAAAAAAAAAAAABAAAAAAEAAAABAAAAAAAAkZWR0cwAAABxlbHN0AAAAAAAAAAEAAAB4AAAEAAAB",
        "AAAAAAIAbWRpYQAAACBtZGhkAAAAAAAAAAAAAAAAAAAyAAAABgBVxAAAAAAALWhkbHIAAAAAAAAAAHZpZGUAAAAAAAAAAAAAAABW",
        "aWRlb0hhbmRsZXIAAAABq21pbmYAAAAUdm1oZAAAAAEAAAAAAAAAAAAAACRkaW5mAAAAHGRyZWYAAAAAAAAAAQAAAAx1cmwgAAAA",
        "AQAAAWtzdGJsAAAAv3N0c2QAAAAAAAAAAQAAAK9hdmMxAAAAAAAAAAEAAAAAAAAAAAAAAAAAAAAAAEAAQABIAAAASAAAAAAAAAAB",
        "FExhdmM2My4xLjEwMSBsaWJ4MjY0AAAAAAAAAAAAAAAAGP//AAAANWF2Y0MBZAAK/+EAGGdkAAqs2UQmwEQAAAMABAAAAwDIPEiW",
        "WAEABmjr48siwP34+AAAAAAQcGFzcAAAAAEAAAABAAAAFGJ0cnQAAAAAAADD1QAAAAAAAAAYc3R0cwAAAAAAAAABAAAAAwAAAgAA",
        "AAAUc3RzcwAAAAAAAAABAAAAAQAAAChjdHRzAAAAAAAAAAMAAAABAAAEAAAAAAEAAAYAAAAAAQAAAgAAAAAcc3RzYwAAAAAAAAAB",
        "AAAAAQAAAAMAAAABAAAAIHN0c3oAAAAAAAAAAAAAAAMAAALWAAAADgAAAAwAAAAUc3RjbwAAAAAAAAABAAAAMAAAAGF1ZHRhAAAA",
        "WW1ldGEAAAAAAAAAIWhkbHIAAAAAAAAAAG1kaXJhcHBsAAAAAAAAAAAAAAAALGlsc3QAAAAkqXRvbwAAABxkYXRhAAAAAQAAAABM",
        "YXZmNjMuMS4xMDE="
    ))
}

/// 在兼容性测试中构造不带 AVCC 扩展的高级配置样本。
fn ffmpeg_high_h264_mp4_without_avcc_extensions() -> Vec<u8> {
    let bytes = ffmpeg_high_h264_mp4();
    let avcc = bytes.windows(4).position(|bytes| bytes == b"avcC").unwrap();
    let size = u32::from_be_bytes(bytes[avcc - 4..avcc].try_into().unwrap()) as usize;
    let mut payload = bytes[avcc + 4..avcc - 4 + size].to_vec();
    assert_eq!(&payload[payload.len() - 4..], &[0xfd, 0xf8, 0xf8, 0x00]);
    payload.truncate(payload.len() - 4);
    replace_mp4_avcc(bytes, payload)
}

/// 在图片上传测试准备阶段构造有效 WebP。
fn valid_webp() -> Vec<u8> {
    let mut bytes = Vec::new();
    image::codecs::webp::WebPEncoder::new_lossless(&mut bytes)
        .write_image(&[24, 48, 96], 1, 1, ExtendedColorType::Rgb8)
        .unwrap();
    bytes
}

/// 在 WebM 样本构造时编码 EBML 元素。
fn ebml_element(id: &[u8], payload: &[u8]) -> Vec<u8> {
    assert!(payload.len() < 127);
    let mut result = id.to_vec();
    result.push(0x80 | payload.len() as u8);
    result.extend_from_slice(payload);
    result
}

/// 在容器校验测试中构造带结构信息的 WebM。
fn structured_webm() -> Vec<u8> {
    let doc_type = ebml_element(&[0x42, 0x82], b"webm");
    let header = ebml_element(&[0x1a, 0x45, 0xdf, 0xa3], &doc_type);
    let track_number = ebml_element(&[0xd7], &[1]);
    let track_type = ebml_element(&[0x83], &[1]);
    let codec = ebml_element(&[0x86], b"V_VP9");
    let mut entry_payload = track_number;
    entry_payload.extend(track_type);
    entry_payload.extend(codec);
    let entry = ebml_element(&[0xae], &entry_payload);
    let tracks = ebml_element(&[0x16, 0x54, 0xae, 0x6b], &entry);
    let cluster = ebml_element(
        &[0x1f, 0x43, 0xb6, 0x75],
        &ebml_element(&[0xa3], &[0x81, 0, 0, 0, 0x82]),
    );
    let mut segment_payload = tracks;
    segment_payload.extend(cluster);
    let segment = ebml_element(&[0x18, 0x53, 0x80, 0x67], &segment_payload);
    [header, segment].concat()
}

/// 在上传测试准备阶段构造有效 WebM。
fn valid_webm() -> Vec<u8> {
    decode_base64(concat!(
        "GkXfo59ChoEBQveBAULygQRC84EIQoKEd2VibUKHgQJChYECGFOAZwEAAAAAAAH1EU2bdLpNu4tTq4QV",
        "SalmU6yBoU27i1OrhBZUrmtTrIHWTbuMU6uEElTDZ1OsggEyTbuMU6uEHFO7a1OsggHf7AEAAAAAAABZ",
        "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
        "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAVSalmsCrXsYMPQkBNgIxMYXZmNjMuMS4xMDFXQYxM",
        "YXZmNjMuMS4xMDFEiYhARAAAAAAAABZUrmvXrgEAAAAAAABO14EBc8WITi+TBaEj/oCcgQAitZyDdW5k",
        "iIEAhoVWX1ZQOYOBASPjg4QCYloA4JCwgRC6gRCagQJVsIRVuYEBVe6BAOwBAAAAAAAAAgAAElTDZ/5z",
        "c59jwIBnyJlFo4dFTkNPREVSRIeMTGF2ZjYzLjEuMTAxc3PZY8CLY8WITi+TBaEj/oBnyKRFo4dFTkNP",
        "REVSRIeXTGF2YzYzLjEuMTAxIGxpYnZweC12cDlnyKFFo4hEVVJBVElPTkSHkzAwOjAwOjAwLjA0MDAw",
        "MDAwMAAfQ7Z1peeBAKOggQAAgIJJg0IAAPAA9gA4JBwYSgAAMGAAABC///1IjAAcU7trkbuPs4EAt4r3",
        "gQHxggG18IED"
    ))
}

/// 在构造 Ogg 页面时计算校验值。
fn ogg_crc(bytes: &[u8]) -> u32 {
    let mut crc = 0_u32;
    for byte in bytes {
        crc ^= u32::from(*byte) << 24;
        for _ in 0..8 {
            crc = if crc & 0x8000_0000 != 0 {
                (crc << 1) ^ 0x04c1_1db7
            } else {
                crc << 1
            };
        }
    }
    crc
}

/// 在 Ogg 视频样本准备阶段构造带校验值的页面。
fn ogg_page(serial: u32, sequence: u32, header_type: u8, packet: &[u8]) -> Vec<u8> {
    let mut page = b"OggS".to_vec();
    page.extend_from_slice(&[0, header_type]);
    page.extend_from_slice(&0_u64.to_le_bytes());
    page.extend_from_slice(&serial.to_le_bytes());
    page.extend_from_slice(&sequence.to_le_bytes());
    page.extend_from_slice(&0_u32.to_le_bytes());
    page.push(1);
    page.push(packet.len() as u8);
    page.extend_from_slice(packet);
    let checksum = ogg_crc(&page).to_le_bytes();
    page[22..26].copy_from_slice(&checksum);
    page
}

/// 在上传测试准备阶段构造有效 Ogg 视频。
fn valid_ogg_video() -> Vec<u8> {
    let mut identification = vec![0; 42];
    identification[..7].copy_from_slice(b"\x80theora");
    identification[7..10].copy_from_slice(&[3, 2, 1]);
    identification[10..12].copy_from_slice(&1_u16.to_be_bytes());
    identification[12..14].copy_from_slice(&1_u16.to_be_bytes());
    identification[14..17].copy_from_slice(&[0, 0, 16]);
    identification[17..20].copy_from_slice(&[0, 0, 16]);
    identification[22..26].copy_from_slice(&30_u32.to_be_bytes());
    identification[26..30].copy_from_slice(&1_u32.to_be_bytes());
    identification[30..33].copy_from_slice(&[0, 0, 1]);
    identification[33..36].copy_from_slice(&[0, 0, 1]);
    let mut comment = b"\x81theora".to_vec();
    comment.extend(2_u32.to_le_bytes());
    comment.extend(b"mh");
    comment.extend(0_u32.to_le_bytes());
    let mut setup = b"\x82theora".to_vec();
    setup.extend([0x55; 16]);
    [
        ogg_page(1, 0, 2, &identification),
        ogg_page(1, 1, 0, &comment),
        ogg_page(1, 2, 0, &setup),
        ogg_page(1, 3, 0, b"\x00\x01"),
    ]
    .concat()
}

/// 在资源限制测试中构造声明样本数异常大的 MP4。
fn declared_sample_count_bomb() -> Vec<u8> {
    let mut data = atom(b"ftyp", b"isom\0\0\0\0");
    let mut stsz = vec![0; 4];
    stsz.extend(1_u32.to_be_bytes());
    stsz.extend(1_000_000_u32.to_be_bytes());
    for _ in 0..16 {
        data.extend(atom(b"trak", &atom(b"stsz", &stsz)));
    }
    data
}

/// 为测试持有临时媒体目录，并在测试结束时清理。
struct TempRoot(PathBuf);

impl TempRoot {
    /// 在上传测试准备阶段创建临时媒体目录。
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("movie_harbor_media_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl AsRef<Path> for TempRoot {
    /// 在测试文件操作时提供临时目录路径。
    fn as_ref(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempRoot {
    /// 在测试结束时清理测试创建的临时目录。
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// 在流式上传测试中按块提供数据并记录读取次数。
struct Chunks {
    declaration_override: Option<u64>,
    chunks: Vec<Bytes>,
    index: usize,
    polls: Arc<AtomicUsize>,
    inspect_before_second: Option<PathBuf>,
}

impl Chunks {
    /// 在测试准备阶段从静态数据块创建数据源及读取次数计数器。
    fn new(chunks: impl IntoIterator<Item = &'static [u8]>) -> (Self, Arc<AtomicUsize>) {
        let polls = Arc::new(AtomicUsize::new(0));
        (
            Self {
                declaration_override: None,
                chunks: chunks.into_iter().map(Bytes::from_static).collect(),
                index: 0,
                polls: polls.clone(),
                inspect_before_second: None,
            },
            polls,
        )
    }

    /// 在上传测试准备阶段从字节构造可观察的分块数据源。
    fn bytes(bytes: Vec<u8>) -> (Self, Arc<AtomicUsize>) {
        let polls = Arc::new(AtomicUsize::new(0));
        (
            Self {
                declaration_override: None,
                chunks: vec![Bytes::from(bytes)],
                index: 0,
                polls: polls.clone(),
                inspect_before_second: None,
            },
            polls,
        )
    }

    /// 在读取第二块前检查暂存目录，供增量写入测试使用。
    fn inspect_incoming_before_second(mut self, root: &Path) -> Self {
        self.inspect_before_second = Some(root.join(".incoming"));
        self
    }
}

impl ChunkSource for Chunks {
    /// 测试源使用实际样本大小声明，声明不符的用例可单独覆盖。
    fn declared_byte_size(&self) -> Option<u64> {
        self.declaration_override
            .or_else(|| Some(self.chunks.iter().map(|chunk| chunk.len() as u64).sum()))
    }

    /// 在读取时提供下一块，并按需检查上一块已写入临时文件。
    fn next_chunk(
        &mut self,
    ) -> Pin<Box<dyn Future<Output = Result<Option<Bytes>, MediaError>> + Send + '_>> {
        // 每次实际轮询才记录消费次数，并在第二块交付前检查首块已落盘，识别整文件缓冲实现。
        Box::pin(async move {
            self.polls.fetch_add(1, Ordering::SeqCst);
            if self.index == 1
                && let Some(incoming) = &self.inspect_before_second
            {
                let sizes = std::fs::read_dir(incoming)
                    .unwrap()
                    .map(|entry| entry.unwrap().metadata().unwrap().len())
                    .collect::<Vec<_>>();
                assert_eq!(sizes, vec![self.chunks[0].len() as u64]);
            }
            let chunk = self.chunks.get(self.index).cloned();
            self.index += usize::from(chunk.is_some());
            Ok(chunk)
        })
    }
}

/// 首块后永久等待的上传数据源，供测试取消正在写入的请求。
struct PausingChunks {
    first: bool,
}

/// 通过开始和释放信号控制首块交付的数据源，供测试并发上传的存储锁顺序。
struct BlockingChunks {
    started: Option<tokio::sync::oneshot::Sender<()>>,
    release: Option<tokio::sync::oneshot::Receiver<()>>,
    finished: bool,
}

impl ChunkSource for BlockingChunks {
    /// 在读取第一块时通知测试并等待释放，控制上传与其他操作的交错。
    fn next_chunk(
        &mut self,
    ) -> Pin<Box<dyn Future<Output = Result<Option<Bytes>, MediaError>> + Send + '_>> {
        let started = self.started.take();
        let release = self.release.take();
        let finished = self.finished;
        self.finished = true;
        // 在异步读取真正开始时通知外层，再等待释放，确保并发任务按测试约定顺序争用锁。
        Box::pin(async move {
            if finished {
                return Ok(None);
            }
            started.unwrap().send(()).unwrap();
            release.unwrap().await.unwrap();
            Ok(Some(Bytes::from_static(PNG)))
        })
    }
}

impl ChunkSource for PausingChunks {
    /// 首次读取返回图片，后续保持等待以便测试取消上传。
    fn next_chunk(
        &mut self,
    ) -> Pin<Box<dyn Future<Output = Result<Option<Bytes>, MediaError>> + Send + '_>> {
        // 首块写入后保持请求未结束，外层才能在临时文件已存在的阶段取消任务并检查清理。
        Box::pin(async move {
            if self.first {
                self.first = false;
                Ok(Some(Bytes::from_static(PNG)))
            } else {
                std::future::pending().await
            }
        })
    }
}

/// 在文件清理测试中注入首次删除失败。
struct FailFirstUnlink {
    failed: AtomicBool,
}

/// 在替换测试中注入首次暂存失败。
struct FailFirstStage {
    failed: AtomicBool,
}

/// 在数据库提交后使操作目录只读，以触发收尾失败。
struct MakeOperationReadOnlyAfterCommit {
    root: PathBuf,
    operation: Mutex<Option<PathBuf>>,
}

/// 在数据库提交后注入 incoming 目录同步失败。
struct FailIncomingSyncAfterCommit {
    committed: AtomicBool,
}

impl StorageHooks for FailIncomingSyncAfterCommit {
    /// 在提交事件后对 incoming 目录同步注入失败，模拟提交后故障。
    fn on_event(&self, event: &StorageEvent) -> std::io::Result<()> {
        if matches!(event, StorageEvent::DatabaseCommitted(_)) {
            self.committed.store(true, Ordering::SeqCst);
        } else if self.committed.load(Ordering::SeqCst)
            && matches!(event, StorageEvent::DirectorySynced(path) if path == ".incoming")
        {
            return Err(std::io::Error::other(
                "injected post-commit marker sync failure",
            ));
        }
        Ok(())
    }
}

impl StorageHooks for MakeOperationReadOnlyAfterCommit {
    /// 在数据库提交时将操作目录设为只读，使后续收尾失败。
    fn on_event(&self, event: &StorageEvent) -> std::io::Result<()> {
        if !matches!(event, StorageEvent::DatabaseCommitted(_)) {
            return Ok(());
        }
        let operation = std::fs::read_dir(self.root.join(".operations"))?
            .next()
            .ok_or_else(|| std::io::Error::other("missing staged replacement operation"))??
            .path();
        std::fs::set_permissions(&operation, std::fs::Permissions::from_mode(0o500))?;
        *self.operation.lock().unwrap() = Some(operation);
        Ok(())
    }
}

impl StorageHooks for FailFirstStage {
    /// 在首次暂存前返回权限错误，以检验替换失败的回滚。
    fn on_event(&self, event: &StorageEvent) -> std::io::Result<()> {
        if matches!(event, StorageEvent::BeforeStage(_))
            && !self.failed.swap(true, Ordering::SeqCst)
        {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "injected replacement staging failure with sensitive detail",
            ));
        }
        Ok(())
    }
}

impl StorageHooks for FailFirstUnlink {
    /// 在首次删除前返回权限错误，以检验清理错误处理。
    fn on_event(&self, event: &StorageEvent) -> std::io::Result<()> {
        if matches!(event, StorageEvent::BeforeUnlink(_))
            && !self.failed.swap(true, Ordering::SeqCst)
        {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "injected unlink failure with sensitive detail",
            ));
        }
        Ok(())
    }
}

/// 在上传测试准备阶段构造指定大小上限的策略。
fn policy(max_bytes: u64) -> UploadPolicy {
    UploadPolicy::new(max_bytes, ["video/mp4", "video/webm"]).unwrap()
}

/// 在上传测试准备阶段创建已迁移的隔离数据库连接。
async fn database() -> DatabaseConnection {
    let url = std::env::var("TEST_DATABASE_URL").expect("TEST_DATABASE_URL is required");
    let admin = Database::connect(&url).await.unwrap();
    // 每个测试使用独立 schema 和 search_path，避免并行测试共享表和数据。
    let schema = format!("media_upload_test_{}", Uuid::new_v4().simple());
    admin
        .execute_unprepared(&format!("CREATE SCHEMA {schema}"))
        .await
        .unwrap();
    let mut options = ConnectOptions::new(url);
    options.set_schema_search_path(schema);
    let db = Database::connect(options).await.unwrap();
    migration::Migrator::up(&db, None).await.unwrap();
    db
}

/// 在上传路由测试前构造指向临时目录的应用配置。
fn config(root: &Path) -> Config {
    Config {
        listen_addr: "127.0.0.1:3000".parse().unwrap(),
        database_url: String::new(),
        media_dir: root.into(),
        cookie_secure: true,
        public_origin: "https://harbor.test".into(),
        allow_insecure_lan_http: false,
        trust_proxy_headers: false,
        trusted_proxy_secret: None,
        mcp_api_key_digest: None,
        max_upload_bytes: 4096,
        allowed_video_mime_types: vec!["video/mp4".into(), "video/webm".into()],
        admin_name: Some("Admin".into()),
        admin_initial_password: Some("initial-password".into()),
    }
}

/// 在替换测试准备阶段创建带可选海报的电影草稿。
async fn draft_movie(db: &DatabaseConnection, poster_asset_id: Option<Uuid>) -> movie::Model {
    movie::ActiveModel {
        id: Set(Uuid::new_v4()),
        name: Set("Draft".into()),
        synopsis: Set(String::new()),
        poster_asset_id: Set(poster_asset_id),
        status: Set("draft".into()),
        version: Set(1),
        ..Default::default()
    }
    .insert(db)
    .await
    .unwrap()
}

/// 在上传或回滚断言前检查指定存储键对应的文件是否存在。
async fn only_file(root: &Path, key: &str) -> bool {
    tokio::fs::metadata(root.join(key)).await.is_ok()
}

/// 在清理断言前递归统计目录中的文件数量。
fn count_files(path: &Path) -> usize {
    std::fs::read_dir(path)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .map(|path| if path.is_dir() { count_files(&path) } else { 1 })
        .sum()
}

#[cfg(unix)]
/// 在恢复测试前写入指定资产与文件身份的待处理标记。
fn write_pending_marker(root: &Path, id: Uuid, key: &str, owner: &Path) -> PathBuf {
    let metadata = std::fs::metadata(owner).unwrap();
    let bytes = std::fs::read(owner).unwrap();
    let marker = root
        .join(".incoming")
        .join(format!("{}.pending", id.simple()));
    std::fs::write(
        &marker,
        serde_json::to_vec(&json!({
            "version": 1,
            "storage_key": key,
            "device": metadata.dev(),
            "inode": metadata.ino(),
            "byte_size": metadata.len(),
            "checksum_sha256": format!("{:x}", Sha256::digest(&bytes)),
        }))
        .unwrap(),
    )
    .unwrap();
    marker
}

/// 在恢复测试前将指定文件时间设为过期。
fn make_stale(path: &Path) {
    let file = std::fs::File::open(path).unwrap();
    file.set_times(
        std::fs::FileTimes::new().set_modified(SystemTime::now() - Duration::from_secs(7200)),
    )
    .unwrap();
}

#[derive(Default)]
/// 在持久化顺序测试中记录存储事件。
struct RecordingHooks {
    events: Mutex<Vec<StorageEvent>>,
    lose_acknowledgement: AtomicBool,
    fail_published_marker: AtomicBool,
}

impl StorageHooks for RecordingHooks {
    /// 在存储事件发生时记录事件，供持久化顺序断言使用。
    fn on_event(&self, event: &StorageEvent) -> std::io::Result<()> {
        self.events.lock().unwrap().push(event.clone());
        if matches!(event, StorageEvent::FileSynced(name) if name.ends_with(".pending"))
            && self.fail_published_marker.swap(false, Ordering::SeqCst)
        {
            return Err(std::io::ErrorKind::StorageFull.into());
        }
        if matches!(event, StorageEvent::ReplacementCommitAcknowledgement)
            && self.lose_acknowledgement.load(Ordering::SeqCst)
        {
            return Err(std::io::Error::other("模拟提交确认丢失"));
        }
        Ok(())
    }
}

/// 在容量读取测试中返回确定结果或注入系统调用失败。
struct FixedCapacityReader {
    capacity: StorageCapacity,
    fail: bool,
}

impl StorageCapacityReader for FixedCapacityReader {
    /// 在测试采样时返回预设容量，失败分支不暴露任何真实路径。
    fn read(&self, _root: BorrowedFd<'_>) -> std::io::Result<StorageCapacity> {
        if self.fail {
            Err(std::io::Error::other("capacity unavailable"))
        } else {
            Ok(self.capacity)
        }
    }
}

#[tokio::test]
/// 验证容量采样使用已打开目录、允许失败并且不产生存储写事件或文件。
async fn storage_capacity_is_injectable_and_read_only() {
    let root = TempRoot::new();
    let hooks = Arc::new(RecordingHooks::default());
    let expected = StorageCapacity {
        total_bytes: 40 * 1024 * 1024 * 1024,
        available_bytes: 10 * 1024 * 1024 * 1024,
    };
    let storage = LocalMediaStorage::initialize_with_hooks_and_capacity_reader(
        root.as_ref(),
        hooks.clone(),
        Arc::new(FixedCapacityReader {
            capacity: expected,
            fail: false,
        }),
    )
    .await
    .unwrap();
    let event_count = hooks.events.lock().unwrap().len();
    let file_count = count_files(root.as_ref());

    assert_eq!(storage.capacity().unwrap(), expected);
    assert_eq!(hooks.events.lock().unwrap().len(), event_count);
    assert_eq!(count_files(root.as_ref()), file_count);

    let failed = LocalMediaStorage::initialize_with_hooks_and_capacity_reader(
        root.as_ref(),
        hooks.clone(),
        Arc::new(FixedCapacityReader {
            capacity: expected,
            fail: true,
        }),
    )
    .await
    .unwrap();
    let event_count = hooks.events.lock().unwrap().len();
    assert_eq!(
        failed.capacity().unwrap_err().kind(),
        std::io::ErrorKind::Other
    );
    assert_eq!(hooks.events.lock().unwrap().len(), event_count);
    assert_eq!(count_files(root.as_ref()), file_count);
}

/// 列出恢复和提升测试中注入的对抗性文件替换动作。
enum AdversarialAction {
    Collision,
    ReplaceParentWithSymlink(PathBuf),
    ReplaceSourceWithSymlink(PathBuf),
}

/// 在指定存储事件执行对抗性文件替换以检验身份保护。
struct AdversarialHooks {
    root: PathBuf,
    action: AdversarialAction,
    fired: AtomicBool,
}

impl StorageHooks for AdversarialHooks {
    /// 在提升前制造目标冲突或替换父目录、源文件为符号链接。
    fn on_event(&self, event: &StorageEvent) -> std::io::Result<()> {
        if !matches!(event, StorageEvent::BeforePromote(_))
            || self.fired.swap(true, Ordering::SeqCst)
        {
            return Ok(());
        }
        let StorageEvent::BeforePromote(key) = event else {
            unreachable!()
        };
        let target = self.root.join(key);
        match &self.action {
            AdversarialAction::Collision => std::fs::write(target, b"collision"),
            AdversarialAction::ReplaceParentWithSymlink(outside) => {
                let parent = target.parent().unwrap();
                let moved = parent.with_extension("moved");
                // 在提升前替换父目录身份，检查操作不会沿新符号链接逃逸。
                std::fs::rename(parent, &moved)?;
                std::os::unix::fs::symlink(outside, parent)?;
                std::fs::write(outside.join(target.file_name().unwrap()), b"outside")
            }
            AdversarialAction::ReplaceSourceWithSymlink(outside) => {
                let part = std::fs::read_dir(self.root.join(".incoming"))?
                    .map(|entry| entry.map(|entry| entry.path()))
                    .collect::<Result<Vec<_>, _>>()?
                    .into_iter()
                    .find(|path| path.extension() == Some(std::ffi::OsStr::new("part")))
                    .ok_or_else(|| std::io::Error::other("missing upload part"))?;
                // 将已准备的分片换成外部符号链接，验证提升会拒绝身份变化。
                std::fs::remove_file(&part)?;
                std::os::unix::fs::symlink(outside, part)
            }
        }
    }
}

/// 记录数据库提交事件，供取消与恢复交错测试等待提交阶段。
struct PauseAfterDatabaseCommit {
    commits: AtomicUsize,
}

/// 在删除受控文件前替换文件身份，以检验不会误删新文件。
struct ReplaceAtOwnedUnlink {
    root: PathBuf,
    replaced: AtomicBool,
    no_quarantine_data_before_claim: AtomicBool,
    key: Mutex<Option<String>>,
}

impl StorageHooks for ReplaceAtOwnedUnlink {
    /// 在删除前保留原文件并换入无关文件，检验删除是否绑定身份。
    fn on_event(&self, event: &StorageEvent) -> std::io::Result<()> {
        let StorageEvent::BeforeUnlink(key) = event else {
            return Ok(());
        };
        if self.replaced.swap(true, Ordering::SeqCst) {
            return Ok(());
        }
        self.no_quarantine_data_before_claim.store(
            std::fs::read_dir(self.root.join(".quarantine"))?.all(|entry| {
                entry
                    .map(|entry| entry.path().extension() != Some(std::ffi::OsStr::new("data")))
                    .unwrap_or(false)
            }),
            Ordering::SeqCst,
        );
        *self.key.lock().unwrap() = Some(key.clone());
        let formal = self.root.join(key);
        // 保留原 inode 并在原路径写入无关文件，检验后续清理不误删替代品。
        std::fs::rename(&formal, formal.with_extension("owned-original"))?;
        std::fs::write(formal, b"UNRELATED REPLACEMENT")
    }
}

impl StorageHooks for PauseAfterDatabaseCommit {
    /// 在数据库提交事件发生时递增计数，供测试判断提交已发生。
    fn on_event(&self, event: &StorageEvent) -> std::io::Result<()> {
        if matches!(event, StorageEvent::DatabaseCommitted(_)) {
            self.commits.fetch_add(1, Ordering::SeqCst);
        }
        Ok(())
    }
}

/// 在上传路由测试中构造并发送认证 JSON 请求。
async fn json_request(
    app: &Router,
    method: &str,
    path: &str,
    payload: Value,
    cookie: Option<&str>,
    csrf: Option<&str>,
    origin: Option<&str>,
) -> Response {
    let mut builder = Request::builder()
        .method(method)
        .uri(path)
        .header("host", "harbor.test")
        .header("content-type", "application/json");
    if let Some(value) = cookie {
        builder = builder.header("cookie", value);
    }
    if let Some(value) = csrf {
        builder = builder.header("x-csrf-token", value);
    }
    if let Some(value) = origin {
        builder = builder.header("origin", value);
    }
    let mut request = builder.body(Body::from(payload.to_string())).unwrap();
    request.extensions_mut().insert(ConnectInfo(
        "127.0.0.1:12345".parse::<std::net::SocketAddr>().unwrap(),
    ));
    app.clone().oneshot(request).await.unwrap()
}

/// 在媒体上传路由测试前登录预置管理员，并读取 Cookie 与 CSRF 令牌。
async fn credentials(app: &Router) -> (String, String) {
    let login = json_request(
        app,
        "POST",
        "/api/admin/login",
        json!({"name":"Admin","password":"initial-password"}),
        None,
        None,
        Some("https://harbor.test"),
    )
    .await;
    assert_eq!(login.status(), StatusCode::OK);
    let cookie = login.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let session = json_request(
        app,
        "GET",
        "/api/admin/session",
        json!(null),
        Some(&cookie),
        None,
        None,
    )
    .await;
    let body: Value =
        serde_json::from_slice(&session.into_body().collect().await.unwrap().to_bytes()).unwrap();
    (cookie, body["csrf_token"].as_str().unwrap().to_owned())
}

/// 在上传路由测试中构造 multipart 请求。
fn multipart_request(
    path: String,
    cookie: Option<&str>,
    csrf: Option<&str>,
    origin: &str,
) -> Request<Body> {
    multipart_file_request(
        path,
        cookie,
        csrf,
        origin,
        "movie.mp4",
        "video/mp4",
        valid_mp4(),
    )
}

/// 在上传路由测试中构造指定文件元数据和内容的 multipart 请求。
fn multipart_file_request(
    path: String,
    cookie: Option<&str>,
    csrf: Option<&str>,
    origin: &str,
    filename: &str,
    mime_type: &str,
    contents: Vec<u8>,
) -> Request<Body> {
    let boundary = "movie-harbor-boundary";
    let mut body = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{filename}\"\r\nContent-Type: {mime_type}\r\n\r\n"
    ).into_bytes();
    body.extend_from_slice(&contents);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    let mut builder = Request::builder()
        .method("POST")
        .uri(&path)
        .header("host", "harbor.test")
        .header("origin", origin)
        .header(
            "content-type",
            format!("multipart/form-data; boundary={boundary}"),
        );
    if path.split('?').next().unwrap().ends_with("/video") {
        builder = builder.header("x-media-byte-size", contents.len());
    }
    if let Some(value) = cookie {
        builder = builder.header("cookie", value);
    }
    if let Some(value) = csrf {
        builder = builder.header("x-csrf-token", value);
    }
    let mut request = builder.body(Body::from(body)).unwrap();
    request.extensions_mut().insert(ConnectInfo(
        "127.0.0.1:12345".parse::<std::net::SocketAddr>().unwrap(),
    ));
    request
}

/// 在协议边界测试中发送自定义原始 multipart 请求。
fn raw_multipart_request(
    path: String,
    cookie: &str,
    csrf: &str,
    boundary: &str,
    body: Vec<u8>,
) -> Request<Body> {
    let mut request = Request::builder()
        .method("POST")
        .uri(path)
        .header("host", "harbor.test")
        .header("origin", "https://harbor.test")
        .header("cookie", cookie)
        .header("x-csrf-token", csrf)
        .header(
            "content-type",
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(Body::from(body))
        .unwrap();
    request.extensions_mut().insert(ConnectInfo(
        "127.0.0.1:12345".parse::<std::net::SocketAddr>().unwrap(),
    ));
    request
}

// Catches buffering the entire body before writing and using the user filename as a disk path.
#[tokio::test]
/// 验证分块上传增量写入并生成不透明系统存储键。
async fn chunks_are_written_incrementally_to_an_opaque_system_key() {
    let root = TempRoot::new();
    let storage = LocalMediaStorage::initialize(root.as_ref()).await.unwrap();
    let (source, polls) = Chunks::new([&PNG[..8], &PNG[8..]]);
    let stored = storage
        .store(
            Uuid::new_v4(),
            MediaKind::Poster,
            "cover.png",
            "image/png",
            &policy(1024),
            source.inspect_incoming_before_second(root.as_ref()),
        )
        .await
        .unwrap();

    assert_eq!(polls.load(Ordering::SeqCst), 3);
    assert_eq!(stored.byte_size, PNG.len() as i64);
    assert!(!stored.storage_key.contains("cover"));
    assert_eq!(stored.storage_key.split('/').count(), 3);
    assert_eq!(
        tokio::fs::read(root.as_ref().join(&stored.storage_key))
            .await
            .unwrap(),
        PNG
    );
    let incoming = std::fs::read_dir(root.as_ref().join(".incoming"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    assert_eq!(incoming.len(), 1);
    assert!(incoming[0].ends_with(".pending"));
}

// Catches two storage mutations running concurrently inside one storage instance.
#[tokio::test]
/// 验证已提升文件完成处理前其他存储修改保持串行。
async fn storage_mutations_are_serialized_until_the_promoted_file_is_resolved() {
    let root = TempRoot::new();
    let storage = LocalMediaStorage::initialize(root.as_ref()).await.unwrap();
    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = tokio::sync::oneshot::channel();
    let first_storage = storage.clone();
    // 第一个上传先取得存储锁并停在分块读取，供下方验证第二个上传尚不能消费请求体。
    let first = tokio::spawn(async move {
        first_storage
            .store(
                Uuid::new_v4(),
                MediaKind::Poster,
                "first.png",
                "image/png",
                &policy(1024),
                BlockingChunks {
                    started: Some(started_tx),
                    release: Some(release_rx),
                    finished: false,
                },
            )
            .await
    });
    started_rx.await.unwrap();

    let (second_source, second_polls) = Chunks::new([PNG]);
    let second_storage = storage.clone();
    // 并发启动第二个上传；其读取计数应直到首个上传的提升文件被处理完才开始增长。
    let second = tokio::spawn(async move {
        second_storage
            .store(
                Uuid::new_v4(),
                MediaKind::Poster,
                "second.png",
                "image/png",
                &policy(1024),
                second_source,
            )
            .await
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(second_polls.load(Ordering::SeqCst), 0);

    release_tx.send(()).unwrap();
    let first_stored = tokio::time::timeout(Duration::from_secs(2), first)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(second_polls.load(Ordering::SeqCst), 0);
    drop(first_stored);
    tokio::time::timeout(Duration::from_secs(2), second)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

// Catches starting with a media root writable by other OS accounts or a public quarantine.
#[cfg(unix)]
#[tokio::test]
/// 验证媒体存储要求独占写权限和私有隔离目录。
async fn storage_requires_exclusive_write_permissions_and_private_quarantine() {
    let unsafe_root = TempRoot::new();
    std::fs::set_permissions(unsafe_root.as_ref(), std::fs::Permissions::from_mode(0o777)).unwrap();
    assert!(
        LocalMediaStorage::initialize(unsafe_root.as_ref())
            .await
            .is_err()
    );

    let safe_root = TempRoot::new();
    let storage = LocalMediaStorage::initialize(safe_root.as_ref())
        .await
        .unwrap();
    let quarantine = storage.root().join(".quarantine");
    let metadata = std::fs::symlink_metadata(quarantine).unwrap();
    assert!(metadata.is_dir());
    assert_eq!(metadata.permissions().mode() & 0o777, 0o700);
}

// Catches a process crash after a random quarantine claim but before unlink.
#[cfg(unix)]
#[tokio::test]
/// 验证启动恢复持久化随机隔离声明以便重试。
async fn startup_restores_a_durable_random_quarantine_claim_for_retry() {
    let root = TempRoot::new();
    let resource = Uuid::new_v4();
    let simple = resource.simple().to_string();
    let key = format!("poster/{}/{}.png", &simple[..2], simple);
    let formal = root.as_ref().join(&key);
    std::fs::create_dir_all(formal.parent().unwrap()).unwrap();
    std::fs::write(&formal, PNG).unwrap();
    let metadata = std::fs::metadata(&formal).unwrap();
    let quarantine = root.as_ref().join(".quarantine");
    std::fs::create_dir(&quarantine).unwrap();
    std::fs::set_permissions(&quarantine, std::fs::Permissions::from_mode(0o700)).unwrap();
    let claim_id = Uuid::new_v4().simple().to_string();
    std::fs::rename(&formal, quarantine.join(format!("{claim_id}.data"))).unwrap();
    std::fs::write(
        quarantine.join(format!("{claim_id}.claim")),
        serde_json::to_vec(&json!({
            "version": 1,
            "storage_key": key,
            "device": metadata.dev(),
            "inode": metadata.ino(),
            "byte_size": PNG.len(),
            "checksum_sha256": format!("{:x}", Sha256::digest(PNG)),
        }))
        .unwrap(),
    )
    .unwrap();

    LocalMediaStorage::initialize(root.as_ref()).await.unwrap();

    assert_eq!(std::fs::read(formal).unwrap(), PNG);
    assert!(std::fs::read_dir(quarantine).unwrap().next().is_none());
}

// Catches replacing a destination that appears after a preflight existence check.
#[tokio::test]
/// 验证提升文件是原子的且遇到目标冲突不覆盖。
async fn promotion_is_atomic_and_never_overwrites_a_collision() {
    let root = TempRoot::new();
    let hooks = Arc::new(AdversarialHooks {
        root: root.as_ref().to_owned(),
        action: AdversarialAction::Collision,
        fired: AtomicBool::new(false),
    });
    let storage = LocalMediaStorage::initialize_with_hooks(root.as_ref(), hooks)
        .await
        .unwrap();
    let id = Uuid::new_v4();
    let simple = id.simple().to_string();
    let key = format!("poster/{}/{}.png", &simple[..2], simple);
    let (source, _) = Chunks::new([PNG]);

    assert!(
        storage
            .store(
                id,
                MediaKind::Poster,
                "cover.png",
                "image/png",
                &policy(1024),
                source
            )
            .await
            .is_err()
    );
    assert_eq!(
        std::fs::read(root.as_ref().join(key)).unwrap(),
        b"collision"
    );
}

// Catches path-based rename following a parent changed to an external symlink mid-operation.
#[cfg(unix)]
#[tokio::test]
/// 验证提交期间替换的父目录符号链接不会被提升操作跟随。
async fn promotion_does_not_follow_a_parent_symlink_substituted_during_commit() {
    let root = TempRoot::new();
    let outside = TempRoot::new();
    let hooks = Arc::new(AdversarialHooks {
        root: root.as_ref().to_owned(),
        action: AdversarialAction::ReplaceParentWithSymlink(outside.as_ref().to_owned()),
        fired: AtomicBool::new(false),
    });
    let storage = LocalMediaStorage::initialize_with_hooks(root.as_ref(), hooks)
        .await
        .unwrap();
    let id = Uuid::new_v4();
    let simple = id.simple().to_string();
    let file_name = format!("{}.png", simple);
    let (source, _) = Chunks::new([PNG]);

    assert!(
        storage
            .store(
                id,
                MediaKind::Poster,
                "cover.png",
                "image/png",
                &policy(1024),
                source
            )
            .await
            .is_err()
    );
    assert_eq!(
        std::fs::read(outside.as_ref().join(file_name)).unwrap(),
        b"outside"
    );
}

// Catches promotion renaming an attacker-substituted source symlink after validating another inode.
#[cfg(unix)]
#[tokio::test]
/// 验证提升拒绝已被外部符号链接替换的源分片。
async fn promotion_rejects_a_source_part_replaced_by_an_external_symlink() {
    let root = TempRoot::new();
    let outside = TempRoot::new();
    let outside_file = outside.as_ref().join("external.png");
    std::fs::write(&outside_file, PNG).unwrap();
    let hooks = Arc::new(AdversarialHooks {
        root: root.as_ref().to_owned(),
        action: AdversarialAction::ReplaceSourceWithSymlink(outside_file.clone()),
        fired: AtomicBool::new(false),
    });
    let storage = LocalMediaStorage::initialize_with_hooks(root.as_ref(), hooks)
        .await
        .unwrap();
    let (source, _) = Chunks::new([PNG]);

    assert!(
        storage
            .store(
                Uuid::new_v4(),
                MediaKind::Poster,
                "cover.png",
                "image/png",
                &policy(1024),
                source,
            )
            .await
            .is_err()
    );
    assert_eq!(std::fs::read(outside_file).unwrap(), PNG);
}

// Catches omitting a file/directory fsync or syncing cross-directory rename endpoints out of order.
#[tokio::test]
/// 验证持久提升按顺序同步新父目录、源和目标。
async fn durable_promotion_syncs_created_parents_source_and_destination_in_order() {
    let db = database().await;
    let root = TempRoot::new();
    let hooks = Arc::new(RecordingHooks::default());
    let storage = LocalMediaStorage::initialize_with_hooks(root.as_ref(), hooks.clone())
        .await
        .unwrap();
    let (source, _) = Chunks::new([PNG]);
    let asset = store_new_asset(
        &db,
        &storage,
        MediaKind::Poster,
        "cover.png",
        "image/png",
        &policy(1024),
        source,
    )
    .await
    .unwrap();
    let parent = asset.storage_key.rsplit_once('/').unwrap().0.to_owned();
    let events = hooks.events.lock().unwrap().clone();

    // 顺序断言先定位必须出现的持久化事件，缺失时立即失败，避免拿默认位置掩盖漏同步。
    let find = |predicate: &dyn Fn(&StorageEvent) -> bool| {
        events
            .iter()
            .position(predicate)
            .expect("required durability event")
    };
    let root_sync = find(&|event| event == &StorageEvent::DirectorySynced(String::new()));
    let kind_sync = find(&|event| event == &StorageEvent::DirectorySynced("poster".into()));
    let temp_sync =
        find(&|event| matches!(event, StorageEvent::FileSynced(name) if name.ends_with(".part")));
    let marker_sync = find(
        &|event| matches!(event, StorageEvent::FileSynced(name) if name.ends_with(".pending")),
    );
    let promote = find(&|event| matches!(event, StorageEvent::Promoted(_)));
    let destination_sync = find(&|event| event == &StorageEvent::DirectorySynced(parent.clone()));
    let source_sync_after = events
        .iter()
        .enumerate()
        .skip(promote + 1)
        .find(|(_, event)| *event == &StorageEvent::DirectorySynced(".incoming".into()))
        .map(|(index, _)| index)
        .expect("source directory sync after rename");
    assert!(root_sync < kind_sync && kind_sync < temp_sync);
    assert!(temp_sync < marker_sync && marker_sync < promote);
    assert!(promote < destination_sync && destination_sync < source_sync_after);
}

// Catches cancellation skipping explicit async error cleanup and leaking a part file.
#[tokio::test]
/// 验证取消上传后删除 incoming 临时分片。
async fn cancelling_an_upload_removes_its_incoming_part_file() {
    let root = TempRoot::new();
    let storage = LocalMediaStorage::initialize(root.as_ref()).await.unwrap();
    let task_storage = storage.clone();
    // 在独立任务中写入首块后暂停，外层观察到临时分片再取消，检验析构清理路径。
    let task = tokio::spawn(async move {
        task_storage
            .store(
                Uuid::new_v4(),
                MediaKind::Poster,
                "cover.png",
                "image/png",
                &policy(1024),
                PausingChunks { first: true },
            )
            .await
    });
    for _ in 0..100 {
        if std::fs::read_dir(root.as_ref().join(".incoming"))
            .unwrap()
            .any(|entry| {
                entry
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .ends_with(".part")
            })
        {
            break;
        }
        tokio::task::yield_now().await;
    }
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    assert_eq!(
        std::fs::read_dir(root.as_ref().join(".incoming"))
            .unwrap()
            .count(),
        0
    );
}

// Catches an unsafe startup sweep deleting fresh/in-progress files or scanning formal media.
#[tokio::test]
/// 验证恢复只清理过期 incoming 分片。
async fn recovery_sweeps_only_stale_incoming_part_files() {
    let db = database().await;
    let root = TempRoot::new();
    let storage = LocalMediaStorage::initialize(root.as_ref()).await.unwrap();
    let incoming = root.as_ref().join(".incoming");
    let stale = incoming.join(format!("{}.part", Uuid::new_v4().simple()));
    let fresh = incoming.join(format!("{}.part", Uuid::new_v4().simple()));
    std::fs::write(&stale, b"stale").unwrap();
    std::fs::write(&fresh, b"fresh").unwrap();
    let stale_file = std::fs::File::open(&stale).unwrap();
    stale_file
        .set_times(
            std::fs::FileTimes::new().set_modified(SystemTime::now() - Duration::from_secs(7200)),
        )
        .unwrap();
    let formal = root.as_ref().join("poster/not-a-controlled-file");
    std::fs::create_dir_all(formal.parent().unwrap()).unwrap();
    std::fs::write(&formal, b"formal").unwrap();

    movie_harbor_api::media::upload::recover_stale_uploads(
        &db,
        &storage,
        Duration::from_secs(3600),
    )
    .await
    .unwrap();

    assert!(!stale.exists());
    assert!(fresh.exists());
    assert!(formal.exists());
}

// Catches one truncated marker aborting startup recovery or preventing safe entries from sweeping.
#[tokio::test]
/// 验证无效恢复标记被保留且不阻断其他扫描。
async fn invalid_recovery_markers_are_retained_without_aborting_the_sweep() {
    let db = database().await;
    let root = TempRoot::new();
    let storage = LocalMediaStorage::initialize(root.as_ref()).await.unwrap();
    let invalid = root
        .as_ref()
        .join(".incoming")
        .join(format!("{}.pending", Uuid::new_v4().simple()));
    let stale_part = root
        .as_ref()
        .join(".incoming")
        .join(format!("{}.part", Uuid::new_v4().simple()));
    std::fs::write(&invalid, b"{truncated").unwrap();
    std::fs::write(&stale_part, b"stale").unwrap();
    make_stale(&invalid);
    make_stale(&stale_part);

    movie_harbor_api::media::upload::recover_stale_uploads(&db, &storage, Duration::ZERO)
        .await
        .unwrap();

    assert!(invalid.exists());
    assert!(!stale_part.exists());
}

// Catches crash-before-promotion recovery deleting an unrelated destination collision.
#[cfg(unix)]
#[tokio::test]
/// 验证恢复删除正式文件前必须核对标记身份。
async fn recovery_requires_marker_identity_before_deleting_a_formal_file() {
    let db = database().await;
    let root = TempRoot::new();
    let storage = LocalMediaStorage::initialize(root.as_ref()).await.unwrap();
    let id = Uuid::new_v4();
    let simple = id.simple().to_string();
    let key = format!("poster/{}/{}.png", &simple[..2], simple);
    let formal = root.as_ref().join(&key);
    std::fs::create_dir_all(formal.parent().unwrap()).unwrap();
    std::fs::write(&formal, b"unrelated collision").unwrap();
    let owner = root
        .as_ref()
        .join(".incoming")
        .join(format!("{}.part", Uuid::new_v4().simple()));
    std::fs::write(&owner, PNG).unwrap();
    let marker = write_pending_marker(root.as_ref(), id, &key, &owner);
    make_stale(&marker);

    movie_harbor_api::media::upload::recover_stale_uploads(&db, &storage, Duration::ZERO)
        .await
        .unwrap();

    assert_eq!(std::fs::read(formal).unwrap(), b"unrelated collision");
    assert!(
        marker.exists(),
        "unproven marker must remain for investigation"
    );
}

// Catches verifying one inode and later unlinking an attacker-replaced filename.
#[cfg(unix)]
#[tokio::test]
/// 验证删除前交换的替代文件不会被恢复操作误删。
async fn recovery_claim_never_deletes_a_replacement_swapped_at_before_unlink() {
    let db = database().await;
    let root = TempRoot::new();
    let hooks = Arc::new(ReplaceAtOwnedUnlink {
        root: root.as_ref().to_owned(),
        replaced: AtomicBool::new(false),
        no_quarantine_data_before_claim: AtomicBool::new(false),
        key: Mutex::new(None),
    });
    let storage = LocalMediaStorage::initialize_with_hooks(root.as_ref(), hooks.clone())
        .await
        .unwrap();
    let id = Uuid::new_v4();
    let simple = id.simple().to_string();
    let key = format!("poster/{}/{}.png", &simple[..2], simple);
    let formal = root.as_ref().join(&key);
    std::fs::create_dir_all(formal.parent().unwrap()).unwrap();
    std::fs::write(&formal, PNG).unwrap();
    // 先为原文件记录身份，故障钩子将在恢复删除前替换该路径。
    let marker = write_pending_marker(root.as_ref(), id, &key, &formal);

    movie_harbor_api::media::upload::recover_stale_uploads(&db, &storage, Duration::ZERO)
        .await
        .unwrap();

    assert!(hooks.replaced.load(Ordering::SeqCst));
    assert!(hooks.no_quarantine_data_before_claim.load(Ordering::SeqCst));
    assert_eq!(std::fs::read(&formal).unwrap(), b"UNRELATED REPLACEMENT");
    assert!(formal.with_extension("owned-original").exists());
    assert!(
        marker.exists(),
        "identity mismatch must retain recovery state"
    );
}

// Catches the known-rollback Drop path unlinking a name that was replaced after validation.
#[tokio::test]
/// 验证回滚清理使用绑定文件身份的相同声明协议。
async fn rollback_cleanup_uses_the_same_identity_bound_claim_protocol() {
    let db = database().await;
    let root = TempRoot::new();
    let hooks = Arc::new(ReplaceAtOwnedUnlink {
        root: root.as_ref().to_owned(),
        replaced: AtomicBool::new(false),
        no_quarantine_data_before_claim: AtomicBool::new(false),
        key: Mutex::new(None),
    });
    let storage = LocalMediaStorage::initialize_with_hooks(root.as_ref(), hooks.clone())
        .await
        .unwrap();
    let (source, _) = Chunks::new([PNG]);

    assert!(matches!(
        replace_attachment(
            &db,
            &storage,
            AttachmentTarget::MoviePoster {
                id: Uuid::new_v4(),
                version: 1,
            },
            "cover.png",
            "image/png",
            &policy(1024),
            source,
        )
        .await,
        Err(MediaError::TargetNotFound)
    ));

    let key = hooks.key.lock().unwrap().clone().unwrap();
    let formal = root.as_ref().join(key);
    assert_eq!(std::fs::read(&formal).unwrap(), b"UNRELATED REPLACEMENT");
    assert!(hooks.no_quarantine_data_before_claim.load(Ordering::SeqCst));
    assert!(formal.with_extension("owned-original").exists());
    assert!(std::fs::read_dir(root.as_ref().join(".incoming"))
        .unwrap()
        .any(|entry| entry.unwrap().path().extension() == Some(std::ffi::OsStr::new("pending"))));
}

// Catches a marker being repointed to a different resource despite matching file metadata.
#[cfg(unix)]
#[tokio::test]
/// 验证恢复标记名称必须匹配正式资源键。
async fn recovery_marker_name_must_match_its_formal_resource_key() {
    let db = database().await;
    let root = TempRoot::new();
    let storage = LocalMediaStorage::initialize(root.as_ref()).await.unwrap();
    let formal_id = Uuid::new_v4();
    let simple = formal_id.simple().to_string();
    let key = format!("poster/{}/{}.png", &simple[..2], simple);
    let formal = root.as_ref().join(&key);
    std::fs::create_dir_all(formal.parent().unwrap()).unwrap();
    std::fs::write(&formal, PNG).unwrap();
    let marker = write_pending_marker(root.as_ref(), Uuid::new_v4(), &key, &formal);
    make_stale(&marker);

    movie_harbor_api::media::upload::recover_stale_uploads(&db, &storage, Duration::ZERO)
        .await
        .unwrap();

    assert!(formal.exists());
    assert!(marker.exists());
}

// Catches a DB failure plus cleanup failure silently leaking a promoted formal file.
#[tokio::test]
/// 验证提升后的数据库路径失败可在启动时恢复。
async fn failed_post_promotion_database_path_is_recoverable_on_startup() {
    let db = database().await;
    let root = TempRoot::new();
    let hooks = Arc::new(FailFirstUnlink {
        failed: AtomicBool::new(false),
    });
    let storage = LocalMediaStorage::initialize_with_hooks(root.as_ref(), hooks)
        .await
        .unwrap();
    let (source, _) = Chunks::new([PNG]);
    assert!(matches!(
        replace_attachment(
            &db,
            &storage,
            AttachmentTarget::MoviePoster {
                id: Uuid::new_v4(),
                version: 1,
            },
            "cover.png",
            "image/png",
            &policy(1024),
            source,
        )
        .await,
        Err(MediaError::TargetNotFound)
    ));
    assert!(
        count_files(root.as_ref()) >= 2,
        "formal file and recovery marker remain"
    );

    let recovered = LocalMediaStorage::initialize(root.as_ref()).await.unwrap();
    movie_harbor_api::media::upload::recover_stale_uploads(&db, &recovered, Duration::from_secs(0))
        .await
        .unwrap();
    assert_eq!(count_files(root.as_ref()), 0);
}

// Catches cancellation after an autocommit reached PostgreSQL deleting its committed file.
#[tokio::test]
/// 验证资产插入提交后取消操作仍保留文件供协调恢复。
async fn cancellation_after_asset_insert_commit_preserves_file_for_reconciliation() {
    let db = database().await;
    let root = TempRoot::new();
    let hooks = Arc::new(PauseAfterDatabaseCommit {
        commits: AtomicUsize::new(0),
    });
    let storage = LocalMediaStorage::initialize_with_hooks(root.as_ref(), hooks.clone())
        .await
        .unwrap();
    let task_db = db.clone();
    let task_storage = storage.clone();
    let (source, _) = Chunks::new([PNG]);
    // 独立登记资产，待钩子确认提交发生后取消任务，验证恢复仍能找到已提交记录与文件。
    let task = tokio::spawn(async move {
        store_new_asset(
            &task_db,
            &task_storage,
            MediaKind::Poster,
            "cover.png",
            "image/png",
            &policy(1024),
            source,
        )
        .await
    });
    while hooks.commits.load(Ordering::SeqCst) == 0 {
        tokio::task::yield_now().await;
    }
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());

    let asset = media_asset::Entity::find().one(&db).await.unwrap().unwrap();
    assert!(root.as_ref().join(&asset.storage_key).is_file());
    assert!(
        std::fs::read_dir(root.as_ref().join(".incoming"))
            .unwrap()
            .any(|entry| entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .ends_with(".pending"))
    );
    movie_harbor_api::media::upload::recover_stale_uploads(&db, &storage, Duration::ZERO)
        .await
        .unwrap();
    assert!(root.as_ref().join(asset.storage_key).is_file());
}

// Catches cancellation after replacement commit deleting the newly referenced formal file.
#[tokio::test]
/// 验证替换提交后取消操作保留新引用和文件。
async fn cancellation_after_replacement_commit_preserves_new_reference_and_file() {
    let db = database().await;
    let root = TempRoot::new();
    let base_storage = LocalMediaStorage::initialize(root.as_ref()).await.unwrap();
    let (old_source, _) = Chunks::new([PNG]);
    let old = store_new_asset(
        &db,
        &base_storage,
        MediaKind::Poster,
        "old.png",
        "image/png",
        &policy(1024),
        old_source,
    )
    .await
    .unwrap();
    let movie = draft_movie(&db, Some(old.id)).await;
    let movie_id = movie.id;
    let hooks = Arc::new(PauseAfterDatabaseCommit {
        commits: AtomicUsize::new(0),
    });
    let storage = LocalMediaStorage::initialize_with_hooks(root.as_ref(), hooks.clone())
        .await
        .unwrap();
    let task_db = db.clone();
    let task_storage = storage.clone();
    let (source, _) = Chunks::new([PNG]);
    // 独立执行替换并在数据库提交后取消，验证新引用和文件不会因请求消失而被回收。
    let task = tokio::spawn(async move {
        replace_attachment(
            &task_db,
            &task_storage,
            AttachmentTarget::MoviePoster {
                id: movie_id,
                version: 1,
            },
            "new.png",
            "image/png",
            &policy(1024),
            source,
        )
        .await
    });
    while hooks.commits.load(Ordering::SeqCst) == 0 {
        tokio::task::yield_now().await;
    }
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());

    let updated = movie::Entity::find_by_id(movie_id)
        .one(&db)
        .await
        .unwrap()
        .unwrap();
    let new_id = updated.poster_asset_id.unwrap();
    assert_ne!(new_id, old.id);
    let new_asset = media_asset::Entity::find_by_id(new_id)
        .one(&db)
        .await
        .unwrap()
        .unwrap();
    assert!(root.as_ref().join(new_asset.storage_key).is_file());
}

// Catches trusting filenames, declared MIME, extensions, or accepting unsupported formats.
#[tokio::test]
/// 验证拒绝路径穿越、伪造 MIME 和不支持的类型。
async fn traversal_spoofed_mime_and_unsupported_types_are_rejected() {
    let root = TempRoot::new();
    let storage = LocalMediaStorage::initialize(root.as_ref()).await.unwrap();

    for name in ["../cover.png", "folder/cover.png", "..\\cover.png"] {
        let (source, _) = Chunks::new([PNG]);
        assert!(matches!(
            storage
                .store(
                    Uuid::new_v4(),
                    MediaKind::Poster,
                    name,
                    "image/png",
                    &policy(1024),
                    source
                )
                .await,
            Err(MediaError::InvalidFileName)
        ));
    }

    for (kind, name, mime, bytes) in [
        (MediaKind::Poster, "cover.png", "image/png", jpeg()),
        (MediaKind::Poster, "cover.jpg", "image/jpeg", PNG),
        (
            MediaKind::Poster,
            "cover.gif",
            "image/gif",
            b"GIF89a".as_slice(),
        ),
        (
            MediaKind::Video,
            "movie.ogv",
            "video/ogg",
            b"OggS\x00\x02movie-harbor-video".as_slice(),
        ),
        (MediaKind::Video, "movie.mp4", "video/mp4", PNG),
    ] {
        let (source, _) = Chunks::new([bytes]);
        assert!(
            storage
                .store(Uuid::new_v4(), kind, name, mime, &policy(1024), source)
                .await
                .is_err()
        );
    }
    assert_eq!(
        std::fs::read_dir(root.as_ref().join(".incoming"))
            .unwrap()
            .count(),
        0
    );
}

// Catches accepting a forged/truncated magic prefix instead of a complete playable container.
#[tokio::test]
/// 验证结构校验接受有效最小文件并拒绝伪造容器。
async fn structured_validation_accepts_valid_minimal_files_and_rejects_forged_containers() {
    let root = TempRoot::new();
    let storage = LocalMediaStorage::initialize(root.as_ref()).await.unwrap();
    let video_policy = UploadPolicy::new(1024 * 1024, ["video/mp4", "video/webm"]).unwrap();

    for (kind, name, mime, bytes) in [
        (MediaKind::Poster, "valid.png", "image/png", PNG.to_vec()),
        (
            MediaKind::Poster,
            "valid.jpg",
            "image/jpeg",
            jpeg().to_vec(),
        ),
        (MediaKind::Poster, "valid.webp", "image/webp", valid_webp()),
        (MediaKind::Video, "valid.mp4", "video/mp4", valid_mp4()),
        (MediaKind::Video, "valid.webm", "video/webm", valid_webm()),
    ] {
        let (source, _) = Chunks::bytes(bytes);
        storage
            .store(Uuid::new_v4(), kind, name, mime, &video_policy, source)
            .await
            .unwrap_or_else(|error| panic!("valid fixture {name} rejected: {error}"));
    }

    let (unsupported_ogg, _) = Chunks::bytes(valid_ogg_video());
    assert!(matches!(
        storage
            .store(
                Uuid::new_v4(),
                MediaKind::Video,
                "formerly-valid.ogv",
                "video/ogg",
                &video_policy,
                unsupported_ogg,
            )
            .await,
        Err(MediaError::UnsupportedType)
    ));

    let audio_ogg = [ogg_page(2, 0, 2, b"\x01vorbis\0"), ogg_page(2, 1, 0, b"\0")].concat();
    let mut invalid_avcc = valid_mp4();
    let avcc = invalid_avcc
        .windows(4)
        .position(|window| window == b"avcC")
        .unwrap();
    invalid_avcc[avcc + 9] &= 0xe0;
    let mut invalid_sample_offset = valid_mp4();
    let stco = invalid_sample_offset
        .windows(4)
        .position(|window| window == b"stco")
        .unwrap();
    invalid_sample_offset[stco + 12..stco + 16].copy_from_slice(&u32::MAX.to_be_bytes());
    let mut mismatched_webm_track = structured_webm();
    let block_track = mismatched_webm_track
        .windows(3)
        .rposition(|window| window == [0xa3, 0x85, 0x81])
        .unwrap()
        + 2;
    mismatched_webm_track[block_track] = 0x82;
    let mut identification = vec![0; 42];
    identification[..7].copy_from_slice(b"\x80theora");
    identification[7..10].copy_from_slice(&[3, 2, 1]);
    identification[10..12].copy_from_slice(&1_u16.to_be_bytes());
    identification[12..14].copy_from_slice(&1_u16.to_be_bytes());
    let bare_theora_headers = [
        ogg_page(3, 0, 2, &identification),
        ogg_page(3, 1, 0, b"\x81theora"),
        ogg_page(3, 2, 0, b"\x82theora"),
        ogg_page(3, 3, 0, b"\0"),
    ]
    .concat();
    for (kind, name, mime, bytes) in [
        (
            MediaKind::Poster,
            "forged.png",
            "image/png",
            b"\x89PNG\r\n\x1a\nnot-a-png".to_vec(),
        ),
        (
            MediaKind::Poster,
            "truncated.jpg",
            "image/jpeg",
            b"\xff\xd8\xff\xe0\0\x10".to_vec(),
        ),
        (
            MediaKind::Poster,
            "forged.webp",
            "image/webp",
            b"RIFF\x04\0\0\0WEBP".to_vec(),
        ),
        (
            MediaKind::Video,
            "magic-only.mp4",
            "video/mp4",
            b"\0\0\0\x18ftypisom\0\0\x02\0isomiso2".to_vec(),
        ),
        (
            MediaKind::Video,
            "unmapped-sample.mp4",
            "video/mp4",
            incomplete_mp4(),
        ),
        (
            MediaKind::Video,
            "invalid-avcc.mp4",
            "video/mp4",
            invalid_avcc,
        ),
        (
            MediaKind::Video,
            "invalid-offset.mp4",
            "video/mp4",
            invalid_sample_offset,
        ),
        (
            MediaKind::Video,
            "truncated.webm",
            "video/webm",
            b"\x1a\x45\xdf\xa3\x84webm".to_vec(),
        ),
        (
            MediaKind::Video,
            "wrong-track.webm",
            "video/webm",
            mismatched_webm_track,
        ),
        (MediaKind::Video, "audio.ogv", "video/ogg", audio_ogg),
        (
            MediaKind::Video,
            "bare-headers.ogv",
            "video/ogg",
            bare_theora_headers,
        ),
    ] {
        let (source, _) = Chunks::bytes(bytes);
        assert!(
            storage
                .store(Uuid::new_v4(), kind, name, mime, &video_policy, source,)
                .await
                .is_err(),
            "forged fixture {name} was accepted"
        );
    }
}

// Catches rejecting real browser-playable MP4s merely because they contain AAC or High avcC data.
#[tokio::test]
/// 验证 MP4 校验接受 FFmpeg 基线加 AAC 和高级配置样本。
async fn mp4_validation_accepts_ffmpeg_baseline_with_aac_and_high_profile() {
    let root = TempRoot::new();
    let storage = LocalMediaStorage::initialize(root.as_ref()).await.unwrap();
    let video_policy = UploadPolicy::new(1024 * 1024, ["video/mp4"]).unwrap();
    for (name, bytes) in [
        ("baseline-aac.mp4", ffmpeg_baseline_h264_aac_mp4()),
        ("high.mp4", ffmpeg_high_h264_mp4()),
        (
            "high-without-extensions.mp4",
            ffmpeg_high_h264_mp4_without_avcc_extensions(),
        ),
    ] {
        let (source, _) = Chunks::bytes(bytes);
        storage
            .store(
                Uuid::new_v4(),
                MediaKind::Video,
                name,
                "video/mp4",
                &video_policy,
                source,
            )
            .await
            .unwrap_or_else(|error| panic!("ffmpeg fixture {name} rejected: {error}"));
    }
}

// Catches rejecting structurally valid HEVC MP4 video sample entries.
#[tokio::test]
/// 验证 MP4 校验接受 hvc1 和 hev1 的 HEVC 样本。
async fn mp4_validation_accepts_hvc1_and_hev1_hevc() {
    let root = TempRoot::new();
    let storage = LocalMediaStorage::initialize(root.as_ref()).await.unwrap();
    let video_policy = UploadPolicy::new(1024 * 1024, ["video/mp4"]).unwrap();
    let mut hev1 = HEVC_HVC1_MP4.to_vec();
    let sample_entry = hev1
        .windows(4)
        .position(|window| window == b"hvc1")
        .expect("fixture must contain an hvc1 sample entry");
    assert_eq!(
        hev1.windows(4).filter(|window| *window == b"hvc1").count(),
        1,
        "fixture must contain exactly one hvc1 sample entry",
    );
    hev1[sample_entry..sample_entry + 4].copy_from_slice(b"hev1");

    for (name, bytes) in [("hvc1.mp4", HEVC_HVC1_MP4.to_vec()), ("hev1.mp4", hev1)] {
        let (source, _) = Chunks::bytes(bytes);
        storage
            .store(
                Uuid::new_v4(),
                MediaKind::Video,
                name,
                "video/mp4",
                &video_policy,
                source,
            )
            .await
            .unwrap_or_else(|error| panic!("HEVC fixture {name} rejected: {error:?}"));
    }
}

// Catches rejecting an otherwise unchanged real HEVC fixture when temporal scalability is unknown.
#[tokio::test]
/// 验证 hvc1 上传接受未知时间层数。
async fn hevc_hvc1_upload_accepts_unknown_temporal_layers() {
    assert_hevc_upload_accepts_unknown_temporal_layers(b"hvc1").await;
}

#[tokio::test]
/// 验证 hev1 上传接受未知时间层数。
async fn hevc_hev1_upload_accepts_unknown_temporal_layers() {
    assert_hevc_upload_accepts_unknown_temporal_layers(b"hev1").await;
}

/// 使用指定样本入口构造未知时间层的 HEVC 并断言上传成功。
async fn assert_hevc_upload_accepts_unknown_temporal_layers(sample_entry: &[u8; 4]) {
    let mut bytes = HEVC_HVC1_MP4.to_vec();
    let hvcc = bytes
        .windows(4)
        .position(|window| window == b"hvcC")
        .expect("fixture must contain hvcC");
    assert_eq!(
        bytes.windows(4).filter(|window| *window == b"hvcC").count(),
        1
    );
    let temporal_layers = hvcc + 4 + 21;
    assert_ne!(bytes[temporal_layers] & 0x38, 0);
    bytes[temporal_layers] &= !0x38;

    let entry = bytes
        .windows(4)
        .position(|window| window == b"hvc1")
        .expect("fixture must contain an hvc1 sample entry");
    assert_eq!(
        bytes.windows(4).filter(|window| *window == b"hvc1").count(),
        1
    );
    bytes[entry..entry + 4].copy_from_slice(sample_entry);

    let root = TempRoot::new();
    let storage = LocalMediaStorage::initialize(root.as_ref()).await.unwrap();
    let video_policy = UploadPolicy::new(1024 * 1024, ["video/mp4"]).unwrap();
    let (source, _) = Chunks::bytes(bytes.clone());
    let stored = storage
        .store(
            Uuid::new_v4(),
            MediaKind::Video,
            "unknown-temporal-layers.mp4",
            "video/mp4",
            &video_policy,
            source,
        )
        .await
        .unwrap_or_else(|error| panic!("HEVC {sample_entry:?} fixture rejected: {error:?}"));
    assert_eq!(
        tokio::fs::read(root.as_ref().join(&stored.storage_key))
            .await
            .unwrap(),
        bytes,
    );
}

/// 在移除 MP4 配置数据后调整受影响的块偏移。
fn shift_mp4_chunk_offsets_after_removal(
    bytes: &mut [u8],
    removed_start: usize,
    removed_length: usize,
) {
    let boxes = bytes
        .windows(4)
        .enumerate()
        .filter_map(|(index, kind)| match kind {
            b"stco" => Some((index, 4_usize)),
            b"co64" => Some((index, 8_usize)),
            _ => None,
        })
        .collect::<Vec<_>>();
    for (box_type, width) in boxes {
        let box_size = u32::from_be_bytes(bytes[box_type - 4..box_type].try_into().unwrap());
        let entry_count =
            u32::from_be_bytes(bytes[box_type + 8..box_type + 12].try_into().unwrap()) as usize;
        assert!(
            16 + entry_count * width <= box_size as usize,
            "fixture contains an invalid chunk offset box",
        );
        let mut cursor = box_type + 12;
        for _ in 0..entry_count {
            let offset = if width == 4 {
                u64::from(u32::from_be_bytes(
                    bytes[cursor..cursor + width].try_into().unwrap(),
                ))
            } else {
                u64::from_be_bytes(bytes[cursor..cursor + width].try_into().unwrap())
            };
            let shifted = if offset >= (removed_start + removed_length) as u64 {
                offset
                    .checked_sub(removed_length as u64)
                    .expect("chunk offset must not underflow")
            } else {
                assert!(
                    offset <= removed_start as u64,
                    "chunk offset must not point inside removed configuration data",
                );
                offset
            };
            if width == 4 {
                bytes[cursor..cursor + width].copy_from_slice(
                    &u32::try_from(shifted)
                        .expect("stco entry must stay within u32")
                        .to_be_bytes(),
                );
            } else {
                bytes[cursor..cursor + width].copy_from_slice(&shifted.to_be_bytes());
            }
            cursor += width;
        }
    }
}

/// 在负面校验测试中从 HEVC 样本移除指定配置数组。
fn remove_hevc_configuration_array(mut bytes: Vec<u8>, removed_type: u8) -> Vec<u8> {
    let hvcc = bytes
        .windows(4)
        .position(|window| window == b"hvcC")
        .expect("fixture must contain hvcC");
    let box_size = u32::from_be_bytes(bytes[hvcc - 4..hvcc].try_into().unwrap()) as usize;
    let payload_start = hvcc + 4;
    let payload_end = hvcc - 4 + box_size;
    let mut cursor = payload_start + 23;
    for _ in 0..bytes[payload_start + 22] {
        let array_header = cursor;
        let nal_type = bytes[array_header] & 0x3f;
        let nal_count = usize::from(u16::from_be_bytes(
            bytes[array_header + 1..array_header + 3]
                .try_into()
                .unwrap(),
        ));
        cursor += 3;
        for _ in 0..nal_count {
            let nal_length = usize::from(u16::from_be_bytes(
                bytes[cursor..cursor + 2].try_into().unwrap(),
            ));
            cursor += 2;
            cursor += nal_length;
        }
        if nal_type == removed_type {
            assert!(cursor <= payload_end);
            let removed_length = cursor - array_header;
            bytes[payload_start + 22] -= 1;
            for index in 4..=hvcc {
                if [
                    b"moov", b"trak", b"mdia", b"minf", b"stbl", b"stsd", b"hvc1", b"hvcC",
                ]
                .iter()
                .any(|kind| bytes[index..index + 4] == **kind)
                {
                    let size = u32::from_be_bytes(bytes[index - 4..index].try_into().unwrap());
                    if index - 4 + size as usize > hvcc {
                        bytes[index - 4..index]
                            .copy_from_slice(&(size - removed_length as u32).to_be_bytes());
                    }
                }
            }
            shift_mp4_chunk_offsets_after_removal(&mut bytes, array_header, removed_length);
            bytes.drain(array_header..cursor);
            let stco = bytes
                .windows(4)
                .position(|window| window == b"stco")
                .expect("fixture must contain stco");
            let first_chunk_offset =
                u32::from_be_bytes(bytes[stco + 12..stco + 16].try_into().unwrap()) as usize;
            let mdat_payload = bytes
                .windows(4)
                .position(|window| window == b"mdat")
                .expect("fixture must contain mdat")
                + 4;
            assert_eq!(first_chunk_offset, mdat_payload);
            return bytes;
        }
    }
    panic!("fixture does not contain HEVC NAL array type {removed_type}");
}

/// 在 HEVC 负面测试中上传指定样本并检查拒绝结果。
async fn assert_hevc_fixture_rejected(name: &str, bytes: Vec<u8>) {
    let root = TempRoot::new();
    let storage = LocalMediaStorage::initialize(root.as_ref()).await.unwrap();
    let (source, _) = Chunks::bytes(bytes);
    let result = storage
        .store(
            Uuid::new_v4(),
            MediaKind::Video,
            name,
            "video/mp4",
            &policy(1024 * 1024),
            source,
        )
        .await;
    assert!(
        matches!(result, Err(MediaError::ContentMismatch)),
        "malformed HEVC fixture {name} was not rejected: {result:?}",
    );
}

// Catches accepting truncated configuration or HEVC tracks without every required parameter set.
#[tokio::test]
/// 验证 HEVC 配置必须包含完整的 hvcC、VPS、SPS 和 PPS。
async fn hevc_configuration_requires_complete_hvcc_vps_sps_and_pps() {
    let mut truncated_hvcc = HEVC_HVC1_MP4.to_vec();
    let hvcc = truncated_hvcc
        .windows(4)
        .position(|window| window == b"hvcC")
        .unwrap();
    truncated_hvcc[hvcc - 4..hvcc].copy_from_slice(&30_u32.to_be_bytes());

    assert_hevc_fixture_rejected("truncated-hvcc.mp4", truncated_hvcc).await;
    for missing_type in [32, 33, 34] {
        assert_hevc_fixture_rejected(
            &format!("missing-{missing_type}.mp4"),
            remove_hevc_configuration_array(HEVC_HVC1_MP4.to_vec(), missing_type),
        )
        .await;
    }
}

// Catches trusting HEVC sample sizes without validating each length-prefixed NAL header.
#[tokio::test]
/// 验证 HEVC 样本拒绝长度溢出及非法 NAL 头。
async fn hevc_samples_reject_length_overflow_and_invalid_nal_headers() {
    let mdat_payload = HEVC_HVC1_MP4
        .windows(4)
        .position(|window| window == b"mdat")
        .unwrap()
        + 4;

    let mut length_overflow = HEVC_HVC1_MP4.to_vec();
    length_overflow[mdat_payload..mdat_payload + 4].copy_from_slice(&u32::MAX.to_be_bytes());
    assert_hevc_fixture_rejected("nal-length-overflow.mp4", length_overflow).await;

    let mut forbidden = HEVC_HVC1_MP4.to_vec();
    forbidden[mdat_payload + 4] |= 0x80;
    assert_hevc_fixture_rejected("forbidden-nal-header.mp4", forbidden).await;

    let mut missing_temporal_id = HEVC_HVC1_MP4.to_vec();
    missing_temporal_id[mdat_payload + 5] &= 0xf8;
    assert_hevc_fixture_rejected("missing-temporal-id.mp4", missing_temporal_id).await;

    let mut no_vcl = HEVC_HVC1_MP4.to_vec();
    no_vcl[mdat_payload + 4] = 32 << 1;
    assert_hevc_fixture_rejected("sample-without-vcl.mp4", no_vcl).await;
}

// Catches broadening MP4 acceptance to unimplemented video codecs.
#[tokio::test]
/// 验证支持 HEVC 不会误接受 AV1 样本入口。
async fn hevc_support_does_not_accept_av1_sample_entries() {
    let mut av1 = HEVC_HVC1_MP4.to_vec();
    let sample_entry = av1.windows(4).position(|window| window == b"hvc1").unwrap();
    av1[sample_entry..sample_entry + 4].copy_from_slice(b"av01");
    assert_hevc_fixture_rejected("unsupported-av1.mp4", av1).await;
}

// Catches trusting only H.264 NAL types or allocating per an untrusted fixed sample count.
#[tokio::test]
/// 验证 MP4 拒绝禁止的 NAL 及异常膨胀的声明数量。
async fn mp4_validation_rejects_forbidden_nals_and_declared_count_amplification() {
    let root = TempRoot::new();
    let storage = LocalMediaStorage::initialize(root.as_ref()).await.unwrap();
    let video_policy = UploadPolicy::new(1024 * 1024, ["video/mp4"]).unwrap();
    let mut forbidden = valid_mp4();
    let mdat = forbidden
        .windows(4)
        .position(|bytes| bytes == b"mdat")
        .unwrap()
        + 4;
    let mut cursor = mdat;
    while cursor < forbidden.len() {
        let length = u32::from_be_bytes(forbidden[cursor..cursor + 4].try_into().unwrap()) as usize;
        forbidden[cursor + 4] |= 0x80;
        cursor += 4 + length;
    }
    for (name, bytes) in [
        ("forbidden.mp4", forbidden),
        ("count-bomb.mp4", declared_sample_count_bomb()),
        (
            "corrupt-metadata.mp4",
            corrupt_ffmpeg_high_h264_mp4_fixture(),
        ),
    ] {
        let (source, _) = Chunks::bytes(bytes);
        let result = tokio::time::timeout(
            Duration::from_secs(2),
            storage.store(
                Uuid::new_v4(),
                MediaKind::Video,
                name,
                "video/mp4",
                &video_policy,
                source,
            ),
        )
        .await
        .unwrap_or_else(|_| panic!("parser did not reject {name} within its bounded budget"));
        assert!(result.is_err(), "malformed fixture {name} was accepted");
    }
}

// Catches accepting parameter sets that expose only IDs but omit required H.264 RBSP syntax.
#[tokio::test]
/// 验证 MP4 拒绝仅包含标识的 SPS 和 PPS。
async fn mp4_validation_rejects_id_only_sps_and_pps() {
    let root = TempRoot::new();
    let storage = LocalMediaStorage::initialize(root.as_ref()).await.unwrap();
    let mut bytes = ffmpeg_high_h264_mp4();
    let avcc = bytes.windows(4).position(|bytes| bytes == b"avcC").unwrap();
    let sps_length = usize::from(u16::from_be_bytes(
        bytes[avcc + 10..avcc + 12].try_into().unwrap(),
    ));
    bytes[avcc + 16..avcc + 12 + sps_length].fill(0);
    bytes[avcc + 16] = 0x80;
    let pps_length_position = avcc + 12 + sps_length + 1;
    let pps_length = usize::from(u16::from_be_bytes(
        bytes[pps_length_position..pps_length_position + 2]
            .try_into()
            .unwrap(),
    ));
    bytes[pps_length_position + 3..pps_length_position + 2 + pps_length].fill(0);
    bytes[pps_length_position + 3] = 0xc0;
    let (source, _) = Chunks::bytes(bytes);

    let result = storage
        .store(
            Uuid::new_v4(),
            MediaKind::Video,
            "id-only.mp4",
            "video/mp4",
            &policy(1024 * 1024),
            source,
        )
        .await;

    assert!(result.is_err());
}

// Catches one valid SPS masking a second individually-invalid forbidden-bit SPS.
#[tokio::test]
/// 验证 MP4 拒绝额外的禁止 SPS。
async fn mp4_validation_rejects_an_additional_forbidden_sps() {
    let root = TempRoot::new();
    let storage = LocalMediaStorage::initialize(root.as_ref()).await.unwrap();
    let mut bytes = ffmpeg_high_h264_mp4();
    let avcc = bytes.windows(4).position(|bytes| bytes == b"avcC").unwrap();
    let sps_length = usize::from(u16::from_be_bytes(
        bytes[avcc + 10..avcc + 12].try_into().unwrap(),
    ));
    let mut extra = bytes[avcc + 10..avcc + 12 + sps_length].to_vec();
    extra[2] |= 0x80;
    for index in 4..=avcc {
        if [
            b"moov", b"trak", b"mdia", b"minf", b"stbl", b"stsd", b"avc1", b"avcC",
        ]
        .iter()
        .any(|kind| bytes[index..index + 4] == **kind)
        {
            let size = u32::from_be_bytes(bytes[index - 4..index].try_into().unwrap());
            if index - 4 + size as usize > avcc {
                bytes[index - 4..index].copy_from_slice(&(size + extra.len() as u32).to_be_bytes());
            }
        }
    }
    bytes[avcc + 9] += 1;
    bytes.splice(avcc + 12 + sps_length..avcc + 12 + sps_length, extra);
    let (source, _) = Chunks::bytes(bytes);

    let result = storage
        .store(
            Uuid::new_v4(),
            MediaKind::Video,
            "extra-forbidden-sps.mp4",
            "video/mp4",
            &policy(1024 * 1024),
            source,
        )
        .await;

    assert!(result.is_err());
}

/// 在 H.264 边界样本构造时编码无符号 Exp-Golomb 位串。
fn unsigned_exp_golomb_bits(value: u32) -> String {
    let encoded = format!("{:b}", u64::from(value) + 1);
    format!("{}{}", "0".repeat(encoded.len() - 1), encoded)
}

/// 在 H.264 边界样本构造时将位串打包为 RBSP 字节。
fn pack_h264_rbsp(mut bits: String) -> Vec<u8> {
    bits.push('1');
    while !bits.len().is_multiple_of(8) {
        bits.push('0');
    }
    let raw = bits
        .as_bytes()
        .chunks(8)
        .map(|byte| {
            byte.iter()
                .fold(0_u8, |value, bit| (value << 1) | (bit - b'0'))
        })
        .collect::<Vec<_>>();
    let mut result = Vec::new();
    let mut zeroes = 0;
    for byte in raw {
        if zeroes >= 2 && byte <= 3 {
            result.push(3);
            zeroes = 0;
        }
        result.push(byte);
        zeroes = if byte == 0 { zeroes + 1 } else { 0 };
    }
    result
}

/// 在解析边界测试中构造极端尺寸的 AVCC。
fn extreme_dimension_avcc() -> Vec<u8> {
    let mut sps = vec![0x67, 66, 0, 30];
    let mut sps_bits = [0, 0, 0, 0, 0].map(unsigned_exp_golomb_bits).concat();
    sps_bits.push('0');
    sps_bits += &unsigned_exp_golomb_bits(65_535);
    sps_bits += &unsigned_exp_golomb_bits(65_535);
    sps_bits += "1100";
    sps.extend(pack_h264_rbsp(sps_bits));

    let mut pps = vec![0x68];
    let mut pps_bits = unsigned_exp_golomb_bits(0) + &unsigned_exp_golomb_bits(0) + "00";
    pps_bits += &unsigned_exp_golomb_bits(1);
    pps_bits += &unsigned_exp_golomb_bits(0);
    pps_bits += &unsigned_exp_golomb_bits(0);
    pps.extend(pack_h264_rbsp(pps_bits));

    let mut payload = vec![1, 66, 0, 30, 0xff, 0xe1];
    payload.extend((sps.len() as u16).to_be_bytes());
    payload.extend(sps);
    payload.push(1);
    payload.extend((pps.len() as u16).to_be_bytes());
    payload.extend(pps);
    payload
}

/// 在边界测试中构造指定尺寸和切片组类型的 AVCC。
fn dimension_slice_group_avcc(width: u32, height: u32, map_type: u32) -> Vec<u8> {
    let mut sps = vec![0x67, 66, 0, 30];
    let mut sps_bits = [0, 0, 0, 0, 0].map(unsigned_exp_golomb_bits).concat();
    sps_bits.push('0');
    sps_bits += &unsigned_exp_golomb_bits(width);
    sps_bits += &unsigned_exp_golomb_bits(height);
    sps_bits += "1100";
    sps.extend(pack_h264_rbsp(sps_bits));

    let mut pps = vec![0x68];
    let mut pps_bits = unsigned_exp_golomb_bits(0) + &unsigned_exp_golomb_bits(0) + "00";
    pps_bits += &unsigned_exp_golomb_bits(1);
    pps_bits += &unsigned_exp_golomb_bits(map_type);
    match map_type {
        0 => {
            pps_bits += &unsigned_exp_golomb_bits(0);
            pps_bits += &unsigned_exp_golomb_bits(0);
        }
        1 => {}
        2 => {
            pps_bits += &unsigned_exp_golomb_bits(0);
            pps_bits += &unsigned_exp_golomb_bits(0);
        }
        3..=5 => {
            pps_bits.push('0');
            pps_bits += &unsigned_exp_golomb_bits(0);
        }
        6 => pps_bits += &unsigned_exp_golomb_bits(u32::MAX),
        _ => unreachable!(),
    }
    pps.extend(pack_h264_rbsp(pps_bits));

    let mut payload = vec![1, 66, 0, 30, 0xff, 0xe1];
    payload.extend((sps.len() as u16).to_be_bytes());
    payload.extend(sps);
    payload.push(1);
    payload.extend((pps.len() as u16).to_be_bytes());
    payload.extend(pps);
    payload
}

/// 在解析测试准备阶段替换 MP4 中的 AVCC 配置。
fn replace_mp4_avcc(mut bytes: Vec<u8>, replacement: Vec<u8>) -> Vec<u8> {
    let avcc = bytes.windows(4).position(|bytes| bytes == b"avcC").unwrap();
    let old_size = u32::from_be_bytes(bytes[avcc - 4..avcc].try_into().unwrap()) as usize;
    let delta = (replacement.len() + 8) as i64 - old_size as i64;
    for index in 4..=avcc {
        if [
            b"moov", b"trak", b"mdia", b"minf", b"stbl", b"stsd", b"avc1", b"avcC",
        ]
        .iter()
        .any(|kind| bytes[index..index + 4] == **kind)
        {
            let size = u32::from_be_bytes(bytes[index - 4..index].try_into().unwrap());
            if index - 4 + size as usize > avcc {
                bytes[index - 4..index]
                    .copy_from_slice(&((i64::from(size) + delta) as u32).to_be_bytes());
            }
        }
    }
    bytes.splice(avcc + 4..avcc - 4 + old_size, replacement);
    bytes
}

// Catches unbounded SPS dimensions overflowing inside dependent PPS slice-group parsing.
#[tokio::test]
/// 验证极端 SPS 尺寸不会使 PPS 解析崩溃。
async fn extreme_sps_dimensions_never_panic_during_pps_parsing() {
    let bytes = replace_mp4_avcc(ffmpeg_high_h264_mp4(), extreme_dimension_avcc());
    let root = TempRoot::new();
    let storage = LocalMediaStorage::initialize(root.as_ref()).await.unwrap();
    let (source, _) = Chunks::bytes(bytes);

    // 用任务边界捕获解析器 panic，使极端尺寸触发的崩溃与正常格式拒绝可分别断言。
    let result = tokio::spawn(async move {
        storage
            .store(
                Uuid::new_v4(),
                MediaKind::Video,
                "extreme.mp4",
                "video/mp4",
                &policy(1_000_000),
                source,
            )
            .await
    })
    .await;

    assert!(result.is_ok(), "upload task panicked: {result:?}");
    assert!(result.unwrap().is_err());
}

// Exercises all PPS slice-group branches with extreme Exp-Golomb dimensions and values.
#[tokio::test]
/// 验证极端 H.264 尺寸及切片组解析受限且不会崩溃。
async fn extreme_h264_dimension_and_slice_group_variants_are_bounded_and_never_panic() {
    for dimension in [512, 65_535, u32::MAX] {
        for map_type in 0..=6 {
            let bytes = replace_mp4_avcc(
                ffmpeg_high_h264_mp4(),
                dimension_slice_group_avcc(dimension, dimension, map_type),
            );
            let root = TempRoot::new();
            let storage = LocalMediaStorage::initialize(root.as_ref()).await.unwrap();
            let (source, _) = Chunks::bytes(bytes);
            let result = tokio::time::timeout(
                Duration::from_secs(2),
                // 任务边界捕获 panic，外层超时限制解析预算，两者分别覆盖极端参数的失控风险。
                tokio::spawn(async move {
                    storage
                        .store(
                            Uuid::new_v4(),
                            MediaKind::Video,
                            "extreme.mp4",
                            "video/mp4",
                            &policy(1_000_000),
                            source,
                        )
                        .await
                }),
            )
            .await
            .unwrap_or_else(|_| panic!("dimension {dimension}, map type {map_type} timed out"));
            assert!(
                result.is_ok(),
                "dimension {dimension}, map type {map_type} panicked: {result:?}"
            );
            assert!(result.unwrap().is_err());
        }
    }
}

// Catches unchecked MP4 slicing and parser panics on arbitrary short malformed inputs.
#[tokio::test]
/// 验证畸形媒体不会触发崩溃且 17 字节 MP4 被拒绝。
async fn malformed_media_never_panics_and_the_17_byte_mp4_is_rejected() {
    let root = TempRoot::new();
    let storage = LocalMediaStorage::initialize(root.as_ref()).await.unwrap();
    let mut cases = vec![(
        "panic.mp4",
        "video/mp4",
        [b"\0\0\0\x11ftyp".as_slice(), &[0; 9]].concat(),
    )];
    for length in 0..128_usize {
        let bytes = (0..length)
            .map(|index| (index.wrapping_mul(73) ^ length) as u8)
            .collect::<Vec<_>>();
        for (name, mime) in [
            ("fuzz.mp4", "video/mp4"),
            ("fuzz.webm", "video/webm"),
            ("fuzz.ogv", "video/ogg"),
            ("fuzz.png", "image/png"),
            ("fuzz.jpg", "image/jpeg"),
            ("fuzz.webp", "image/webp"),
        ] {
            cases.push((name, mime, bytes.clone()));
        }
    }
    let fuzz_policy = UploadPolicy::new(1024, ["video/mp4", "video/webm"]).unwrap();
    for (name, mime, bytes) in cases {
        let task_storage = storage.clone();
        let task_policy = fuzz_policy.clone();
        let (source, _) = Chunks::bytes(bytes);
        // 每个畸形样本单独运行，以任务结果区分解析器崩溃与预期的媒体校验失败。
        let joined = tokio::spawn(async move {
            task_storage
                .store(
                    Uuid::new_v4(),
                    if mime.starts_with("image/") {
                        MediaKind::Poster
                    } else {
                        MediaKind::Video
                    },
                    name,
                    mime,
                    &task_policy,
                    source,
                )
                .await
        })
        .await;
        assert!(joined.is_ok(), "parser panicked for malformed input");
        assert!(joined.unwrap().is_err());
    }
}

// Catches enforcing only a Content-Length header or polling/buffering after the byte limit is known exceeded.
#[tokio::test]
/// 验证流式上传达到字节上限时停止继续读取。
async fn byte_limit_is_enforced_while_streaming_and_stops_polling() {
    let root = TempRoot::new();
    let storage = LocalMediaStorage::initialize(root.as_ref()).await.unwrap();
    let (source, polls) = Chunks::new([&PNG[..8], &PNG[8..16], &PNG[16..]]);
    assert!(matches!(
        storage
            .store(
                Uuid::new_v4(),
                MediaKind::Poster,
                "cover.png",
                "image/png",
                &policy(12),
                source
            )
            .await,
        Err(MediaError::TooLarge)
    ));
    assert_eq!(polls.load(Ordering::SeqCst), 2);
    assert_eq!(
        std::fs::read_dir(root.as_ref().join(".incoming"))
            .unwrap()
            .count(),
        0
    );
}

// Catches a failed old-file stage switching the reference or leaking the promoted replacement.
#[tokio::test]
/// 验证替换失败保留旧引用并删除新文件。
async fn failed_replacement_preserves_old_reference_and_removes_new_artifact() {
    let db = database().await;
    let root = TempRoot::new();
    let base_storage = LocalMediaStorage::initialize(root.as_ref()).await.unwrap();
    let (old_source, _) = Chunks::new([PNG]);
    let old = store_new_asset(
        &db,
        &base_storage,
        MediaKind::Poster,
        "old.png",
        "image/png",
        &policy(1024),
        old_source,
    )
    .await
    .unwrap();
    let movie = draft_movie(&db, Some(old.id)).await;
    let storage = LocalMediaStorage::initialize_with_hooks(
        root.as_ref(),
        Arc::new(FailFirstStage {
            failed: AtomicBool::new(false),
        }),
    )
    .await
    .unwrap();

    let (new_source, _) = Chunks::new([jpeg()]);
    let error = replace_attachment(
        &db,
        &storage,
        AttachmentTarget::MoviePoster {
            id: movie.id,
            version: 1,
        },
        "new.jpg",
        "image/jpeg",
        &policy(1024),
        new_source,
    )
    .await
    .unwrap_err();
    let response = error.into_response();
    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    let response: Value =
        serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(
        response,
        json!({"error":"media replacement failed","code":"media_replace_failed"})
    );

    let unchanged = movie::Entity::find_by_id(movie.id)
        .one(&db)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(unchanged.poster_asset_id, Some(old.id));
    assert!(only_file(root.as_ref(), &old.storage_key).await);
    assert_eq!(media_asset::Entity::find().all(&db).await.unwrap().len(), 1);
    assert_eq!(count_files(root.as_ref()), 1);
}

// Catches a post-commit registration failure being reported as if the old reference survived.
#[tokio::test]
/// 验证替换注册失败时报告已提交状态。
async fn replacement_registration_failure_reports_committed_state() {
    let db = database().await;
    let root = TempRoot::new();
    let base_storage = LocalMediaStorage::initialize(root.as_ref()).await.unwrap();
    let (old_source, _) = Chunks::new([PNG]);
    let old = store_new_asset(
        &db,
        &base_storage,
        MediaKind::Poster,
        "old.png",
        "image/png",
        &policy(1024),
        old_source,
    )
    .await
    .unwrap();
    let movie = draft_movie(&db, Some(old.id)).await;
    let storage = LocalMediaStorage::initialize_with_hooks(
        root.as_ref(),
        Arc::new(FailIncomingSyncAfterCommit {
            committed: AtomicBool::new(false),
        }),
    )
    .await
    .unwrap();

    let (new_source, _) = Chunks::new([jpeg()]);
    let error = replace_attachment(
        &db,
        &storage,
        AttachmentTarget::MoviePoster {
            id: movie.id,
            version: 1,
        },
        "new.jpg",
        "image/jpeg",
        &policy(1024),
        new_source,
    )
    .await
    .unwrap_err();
    let response = error.into_response();
    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    let response: Value =
        serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(
        response,
        json!({"error":"media replacement finalization failed","code":"media_replace_finalization_failed"})
    );
    let updated = movie::Entity::find_by_id(movie.id)
        .one(&db)
        .await
        .unwrap()
        .unwrap();
    assert_ne!(updated.poster_asset_id, Some(old.id));
    assert!(
        media_asset::Entity::find_by_id(old.id)
            .one(&db)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        std::fs::read_dir(root.as_ref().join(".operations"))
            .unwrap()
            .next()
            .is_some(),
        "the old file removal manifest remains for startup recovery"
    );
}

// Catches a database commit failure leaving the old file staged or the new file registered.
#[tokio::test]
/// 提交响应错误但事务实际回滚时，启动按数据库状态恢复旧文件并清理新文件。
async fn startup_restores_rolled_back_replacement_after_commit_error() {
    let db = database().await;
    let root = TempRoot::new();
    let storage = LocalMediaStorage::initialize(root.as_ref()).await.unwrap();
    let (old_source, _) = Chunks::new([PNG]);
    let old = store_new_asset(
        &db,
        &storage,
        MediaKind::Poster,
        "old.png",
        "image/png",
        &policy(1024),
        old_source,
    )
    .await
    .unwrap();
    let movie = draft_movie(&db, Some(old.id)).await;
    // reject_replaced_asset_delete 在提交时拒绝旧资产删除，使替换进入提交结果未知的恢复路径。
    db.execute_unprepared(
        "CREATE FUNCTION reject_replaced_asset_delete() RETURNS trigger LANGUAGE plpgsql AS $$ \
         BEGIN RAISE EXCEPTION 'forced deferred replacement failure'; END $$; \
         CREATE CONSTRAINT TRIGGER reject_replaced_asset_delete \
         AFTER DELETE ON media_asset DEFERRABLE INITIALLY DEFERRED \
         FOR EACH ROW EXECUTE FUNCTION reject_replaced_asset_delete()",
    )
    .await
    .unwrap();

    let (new_source, _) = Chunks::new([jpeg()]);
    let error = replace_attachment(
        &db,
        &storage,
        AttachmentTarget::MoviePoster {
            id: movie.id,
            version: 1,
        },
        "new.jpg",
        "image/jpeg",
        &policy(1024),
        new_source,
    )
    .await
    .unwrap_err();
    let response = error.into_response();
    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    let response: Value =
        serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(
        response,
        json!({"error":"media replacement result unknown","code":"media_replace_outcome_unknown"})
    );
    // COMMIT 错误后保留两侧依据，真正的启动恢复通过数据库最终状态选择旧文件。
    assert!(!only_file(root.as_ref(), &old.storage_key).await);
    let _app = app::build(db.clone(), &config(root.as_ref()))
        .await
        .unwrap();
    let unchanged = movie::Entity::find_by_id(movie.id)
        .one(&db)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(unchanged.poster_asset_id, Some(old.id));
    assert!(only_file(root.as_ref(), &old.storage_key).await);
    assert!(
        media_asset::Entity::find_by_id(old.id)
            .one(&db)
            .await
            .unwrap()
            .is_some()
    );
    assert_eq!(media_asset::Entity::find().all(&db).await.unwrap().len(), 1);
    assert_eq!(count_files(root.as_ref()), 1);
}

// Catches a post-commit finish failure losing the durable removal manifest or reporting success.
#[tokio::test]
/// 验证替换收尾失败保留清单并返回稳定错误。
async fn replacement_finish_failure_preserves_manifest_and_returns_stable_error() {
    let db = database().await;
    let root = TempRoot::new();
    let base_storage = LocalMediaStorage::initialize(root.as_ref()).await.unwrap();
    let (old_source, _) = Chunks::new([PNG]);
    let old = store_new_asset(
        &db,
        &base_storage,
        MediaKind::Poster,
        "old.png",
        "image/png",
        &policy(1024),
        old_source,
    )
    .await
    .unwrap();
    let movie = draft_movie(&db, Some(old.id)).await;
    let hooks = Arc::new(MakeOperationReadOnlyAfterCommit {
        root: root.as_ref().to_owned(),
        operation: Mutex::new(None),
    });
    let storage = LocalMediaStorage::initialize_with_hooks(root.as_ref(), hooks.clone())
        .await
        .unwrap();

    let (new_source, _) = Chunks::new([jpeg()]);
    let error = replace_attachment(
        &db,
        &storage,
        AttachmentTarget::MoviePoster {
            id: movie.id,
            version: 1,
        },
        "new.jpg",
        "image/jpeg",
        &policy(1024),
        new_source,
    )
    .await
    .unwrap_err();
    let operation = hooks.operation.lock().unwrap().clone().unwrap();
    std::fs::set_permissions(&operation, std::fs::Permissions::from_mode(0o700)).unwrap();
    let response = error.into_response();
    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    let response: Value =
        serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(
        response,
        json!({"error":"media replacement finalization failed","code":"media_replace_finalization_failed"})
    );
    let updated = movie::Entity::find_by_id(movie.id)
        .one(&db)
        .await
        .unwrap()
        .unwrap();
    assert_ne!(updated.poster_asset_id, Some(old.id));
    let new = media_asset::Entity::find_by_id(updated.poster_asset_id.unwrap())
        .one(&db)
        .await
        .unwrap()
        .unwrap();
    assert!(only_file(root.as_ref(), &new.storage_key).await);
    assert!(!root.as_ref().join(&old.storage_key).exists());
    assert!(
        media_asset::Entity::find_by_id(old.id)
            .one(&db)
            .await
            .unwrap()
            .is_none()
    );
    let operations = std::fs::read_dir(root.as_ref().join(".operations"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect::<Vec<_>>();
    assert_eq!(operations.len(), 1);
    assert!(operations[0].join("manifest.json").is_file());
    assert!(operations[0].join("00000000.data").is_file());
}

// Catches media routes bypassing the content lifecycle's draft-only editing rule.
#[tokio::test]
/// 验证已发布内容的附件不能替换且不留下新文件。
async fn published_attachment_cannot_be_replaced_and_leaves_no_new_file() {
    let db = database().await;
    let root = TempRoot::new();
    let storage = LocalMediaStorage::initialize(root.as_ref()).await.unwrap();
    let (old_source, _) = Chunks::new([PNG]);
    let old = store_new_asset(
        &db,
        &storage,
        MediaKind::Poster,
        "old.png",
        "image/png",
        &policy(1024),
        old_source,
    )
    .await
    .unwrap();
    let mut published = draft_movie(&db, Some(old.id)).await.into_active_model();
    published.status = Set("published".into());
    let published = published.update(&db).await.unwrap();

    let (new_source, _) = Chunks::new([jpeg()]);
    assert!(
        replace_attachment(
            &db,
            &storage,
            AttachmentTarget::MoviePoster {
                id: published.id,
                version: 1,
            },
            "new.jpg",
            "image/jpeg",
            &policy(1024),
            new_source,
        )
        .await
        .is_err()
    );
    let unchanged = movie::Entity::find_by_id(published.id)
        .one(&db)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(unchanged.poster_asset_id, Some(old.id));
    assert_eq!(count_files(root.as_ref()), 1);
}

// Catches any slot retaining the old asset/file or falling back to asynchronous cleanup.
#[tokio::test]
/// 验证各附件槽位替换在响应前同步删除旧资产。
async fn replacement_synchronously_removes_old_assets_for_every_attachment_slot() {
    let db = database().await;
    let root = TempRoot::new();
    let storage = LocalMediaStorage::initialize(root.as_ref()).await.unwrap();
    let mut old_assets = Vec::new();
    for (kind, name, mime, bytes) in [
        (
            MediaKind::Poster,
            "movie-poster.png",
            "image/png",
            PNG.to_vec(),
        ),
        (
            MediaKind::Video,
            "movie-video.mp4",
            "video/mp4",
            valid_mp4(),
        ),
        (
            MediaKind::Poster,
            "series-poster.png",
            "image/png",
            PNG.to_vec(),
        ),
        (
            MediaKind::Video,
            "episode-video.mp4",
            "video/mp4",
            valid_mp4(),
        ),
    ] {
        let (source, _) = Chunks::bytes(bytes);
        old_assets.push(
            store_new_asset(&db, &storage, kind, name, mime, &policy(4096), source)
                .await
                .unwrap(),
        );
    }
    let movie = movie::ActiveModel {
        id: Set(Uuid::new_v4()),
        name: Set("Movie slots".into()),
        synopsis: Set(String::new()),
        poster_asset_id: Set(Some(old_assets[0].id)),
        video_asset_id: Set(Some(old_assets[1].id)),
        status: Set("draft".into()),
        version: Set(1),
        ..Default::default()
    }
    .insert(&db)
    .await
    .unwrap();
    let series = series::ActiveModel {
        id: Set(Uuid::new_v4()),
        name: Set("Series slots".into()),
        synopsis: Set(String::new()),
        poster_asset_id: Set(Some(old_assets[2].id)),
        status: Set("draft".into()),
        version: Set(1),
        ..Default::default()
    }
    .insert(&db)
    .await
    .unwrap();
    let season = season::ActiveModel {
        id: Set(Uuid::new_v4()),
        series_id: Set(series.id),
        number: Set(1),
        name: Set(None),
    }
    .insert(&db)
    .await
    .unwrap();
    let episode = episode::ActiveModel {
        id: Set(Uuid::new_v4()),
        season_id: Set(season.id),
        number: Set(1),
        name: Set("Episode slot".into()),
        video_asset_id: Set(Some(old_assets[3].id)),
        status: Set("draft".into()),
        version: Set(1),
        ..Default::default()
    }
    .insert(&db)
    .await
    .unwrap();
    let replacements = [
        (
            AttachmentTarget::MoviePoster {
                id: movie.id,
                version: 1,
            },
            "new-movie-poster.jpg",
            "image/jpeg",
            jpeg().to_vec(),
        ),
        (
            AttachmentTarget::MovieVideo {
                id: movie.id,
                version: 2,
            },
            "new-movie-video.mp4",
            "video/mp4",
            valid_mp4(),
        ),
        (
            AttachmentTarget::SeriesPoster {
                id: series.id,
                version: 1,
            },
            "new-series-poster.jpg",
            "image/jpeg",
            jpeg().to_vec(),
        ),
        (
            AttachmentTarget::EpisodeVideo {
                id: episode.id,
                version: 1,
                series_version: None,
            },
            "new-episode-video.mp4",
            "video/mp4",
            valid_mp4(),
        ),
    ];
    for ((target, name, mime, bytes), old) in replacements.into_iter().zip(&old_assets) {
        let (source, _) = Chunks::bytes(bytes);
        let new = replace_attachment(&db, &storage, target, name, mime, &policy(4096), source)
            .await
            .unwrap();
        assert!(only_file(root.as_ref(), &new.storage_key).await);
        assert!(!root.as_ref().join(&old.storage_key).exists());
        assert!(
            media_asset::Entity::find_by_id(old.id)
                .one(&db)
                .await
                .unwrap()
                .is_none()
        );
    }
}

/// 在未提交替换期间并发触发恢复，验证新文件注册前受保护。
async fn run_recovery_during_uncommitted_replacement() {
    let db = database().await;
    let root = TempRoot::new();
    let storage = LocalMediaStorage::initialize(root.as_ref()).await.unwrap();
    let movie = draft_movie(&db, None).await;

    let lock_key = i64::from_be_bytes(
        Uuid::new_v4().as_bytes()[..8]
            .try_into()
            .expect("UUID prefix is eight bytes"),
    );
    // pause_replacement_update 在电影 UPDATE 前等待咨询锁，将替换固定在引用切换的临界阶段。
    db.execute_unprepared(&format!(
        "CREATE FUNCTION pause_replacement_update() RETURNS trigger LANGUAGE plpgsql AS $$ \
         BEGIN PERFORM pg_advisory_xact_lock({lock_key}); RETURN NEW; END $$; \
         CREATE TRIGGER pause_replacement_update BEFORE UPDATE ON movie \
         FOR EACH ROW EXECUTE FUNCTION pause_replacement_update()"
    ))
    .await
    .unwrap();
    let mut blocker_options = ConnectOptions::new(
        std::env::var("TEST_DATABASE_URL").expect("TEST_DATABASE_URL is required"),
    );
    blocker_options.max_connections(1).min_connections(1);
    let blocker = Database::connect(blocker_options).await.unwrap();
    blocker
        .execute_unprepared(&format!("SELECT pg_advisory_lock({lock_key})"))
        .await
        .unwrap();

    let upload_db = db.clone();
    let upload_storage = storage.clone();
    let movie_id = movie.id;
    let (source, _) = Chunks::new([jpeg()]);
    // 咨询锁使替换在更新电影前暂停，从而并发启动恢复检查临界区。
    let mut upload = tokio::spawn(async move {
        replace_attachment(
            &upload_db,
            &upload_storage,
            AttachmentTarget::MoviePoster {
                id: movie_id,
                version: 1,
            },
            "new.jpg",
            "image/jpeg",
            &policy(1024),
            source,
        )
        .await
    });
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let waiting = blocker
                .query_one(Statement::from_string(
                    DatabaseBackend::Postgres,
                    "SELECT EXISTS (SELECT 1 FROM pg_stat_activity \
                     WHERE wait_event_type='Lock' AND wait_event='advisory' \
                     AND query ILIKE '%UPDATE%movie%') AS waiting",
                ))
                .await
                .unwrap()
                .unwrap()
                .try_get::<bool>("", "waiting")
                .unwrap();
            if waiting {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("replacement did not pause after inspecting the old slot");

    let recovery_db = db.clone();
    let recovery_storage = storage.clone();
    // 在替换尚未注册新文件时启动恢复，验证恢复必须等待存储锁。
    let mut recovery = tokio::spawn(async move {
        movie_harbor_api::media::upload::recover_stale_uploads(
            &recovery_db,
            &recovery_storage,
            Duration::ZERO,
        )
        .await
    });
    assert!(
        tokio::time::timeout(Duration::from_millis(200), &mut recovery)
            .await
            .is_err(),
        "recovery crossed the replacement's storage critical section before registration"
    );
    // 释放数据库屏障后替换才能完成，随后恢复继续并核对新文件仍存在。
    blocker
        .execute_unprepared(&format!("SELECT pg_advisory_unlock({lock_key})"))
        .await
        .unwrap();
    let new = tokio::time::timeout(Duration::from_secs(5), &mut upload)
        .await
        .expect("replacement remained blocked")
        .unwrap()
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), &mut recovery)
        .await
        .expect("recovery remained blocked")
        .unwrap()
        .unwrap();

    let updated = movie::Entity::find_by_id(movie.id)
        .one(&db)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(updated.poster_asset_id, Some(new.id));
    assert!(root.as_ref().join(&new.storage_key).is_file());
    assert!(
        std::fs::read_dir(root.as_ref().join(".incoming"))
            .unwrap()
            .next()
            .is_none()
    );
}

// Catches an empty old slot dropping the transferred mutation guard before commit/registration.
#[tokio::test]
/// 验证空槽位替换在新文件登记前阻止恢复介入。
async fn empty_slot_replacement_keeps_recovery_out_until_the_new_file_is_registered() {
    run_recovery_during_uncommitted_replacement().await;
}

// Catches omitting the route or bypassing the shared administrator middleware.
#[tokio::test]
/// 验证媒体上传路由已注册且要求认证。
async fn media_upload_routes_are_registered_and_require_authentication() {
    let db = database().await;
    let root = TempRoot::new();
    let movie = draft_movie(&db, None).await;
    let app = app::build(db.clone(), &config(root.as_ref()))
        .await
        .unwrap();
    let path = format!("/api/admin/media/movies/{}/video?version=1", movie.id);
    assert_eq!(
        app.clone()
            .oneshot(multipart_request(
                path.clone(),
                None,
                None,
                "https://harbor.test"
            ))
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    let (cookie, csrf) = credentials(&app).await;
    assert_eq!(
        app.clone()
            .oneshot(multipart_request(
                path.clone(),
                Some(&cookie),
                None,
                "https://harbor.test"
            ))
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        app.clone()
            .oneshot(multipart_request(
                path.clone(),
                Some(&cookie),
                Some(&csrf),
                "https://evil.test"
            ))
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    let response = app
        .clone()
        .oneshot(multipart_request(
            path.clone(),
            Some(&cookie),
            Some(&csrf),
            "https://harbor.test",
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let updated = movie::Entity::find_by_id(movie.id)
        .one(&db)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(updated.version, 2);
    let video = media_asset::Entity::find_by_id(updated.video_asset_id.unwrap())
        .one(&db)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(video.mime_type, "video/mp4");
    assert!(only_file(root.as_ref(), &video.storage_key).await);

    let stale = app
        .clone()
        .oneshot(multipart_request(
            path,
            Some(&cookie),
            Some(&csrf),
            "https://harbor.test",
        ))
        .await
        .unwrap();
    assert_eq!(stale.status(), StatusCode::CONFLICT);
    assert_eq!(
        movie::Entity::find_by_id(movie.id)
            .one(&db)
            .await
            .unwrap()
            .unwrap()
            .version,
        2
    );

    let missing_version = app
        .oneshot(multipart_request(
            format!("/api/admin/media/movies/{}/video", movie.id),
            Some(&cookie),
            Some(&csrf),
            "https://harbor.test",
        ))
        .await
        .unwrap();
    assert_eq!(missing_version.status(), StatusCode::BAD_REQUEST);
}

// Catches dropping or renaming the stable client-facing code for declared/actual content mismatches.
#[tokio::test]
/// 验证上传内容不匹配时返回稳定错误码。
async fn content_mismatch_response_has_stable_code() {
    let db = database().await;
    let root = TempRoot::new();
    let movie = draft_movie(&db, None).await;
    let app = app::build(db, &config(root.as_ref())).await.unwrap();
    let (cookie, csrf) = credentials(&app).await;

    let response = app
        .oneshot(multipart_file_request(
            format!("/api/admin/media/movies/{}/video?version=1", movie.id),
            Some(&cookie),
            Some(&csrf),
            "https://harbor.test",
            "invalid.mp4",
            "video/mp4",
            b"not an mp4".to_vec(),
        ))
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);
    let body: Value =
        serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(
        body,
        json!({
            "error": "media content does not match its declared type",
            "code": "media_content_mismatch"
        })
    );
}

// Characterizes every registered attachment target before their handlers share one upload path.
#[tokio::test]
/// 验证电影、剧集和单集上传路由遵守共同附件契约。
async fn movie_series_and_episode_routes_share_the_attachment_contract() {
    let db = database().await;
    let root = TempRoot::new();
    let movie = draft_movie(&db, None).await;
    let series = series::ActiveModel {
        id: Set(Uuid::new_v4()),
        name: Set("Series".into()),
        synopsis: Set(String::new()),
        status: Set("draft".into()),
        version: Set(1),
        ..Default::default()
    }
    .insert(&db)
    .await
    .unwrap();
    let season = season::ActiveModel {
        id: Set(Uuid::new_v4()),
        series_id: Set(series.id),
        number: Set(1),
        name: Set(None),
    }
    .insert(&db)
    .await
    .unwrap();
    let episode = episode::ActiveModel {
        id: Set(Uuid::new_v4()),
        season_id: Set(season.id),
        number: Set(1),
        name: Set("Pilot".into()),
        status: Set("draft".into()),
        version: Set(1),
        ..Default::default()
    }
    .insert(&db)
    .await
    .unwrap();
    let app = app::build(db.clone(), &config(root.as_ref()))
        .await
        .unwrap();
    let (cookie, csrf) = credentials(&app).await;

    let missing_movie_version = app
        .clone()
        .oneshot(multipart_file_request(
            format!("/api/admin/media/movies/{}/poster", movie.id),
            Some(&cookie),
            Some(&csrf),
            "https://harbor.test",
            "poster.png",
            "image/png",
            PNG.to_vec(),
        ))
        .await
        .unwrap();
    assert_eq!(missing_movie_version.status(), StatusCode::BAD_REQUEST);

    let movie_poster = app
        .clone()
        .oneshot(multipart_file_request(
            format!("/api/admin/media/movies/{}/poster?version=1", movie.id),
            Some(&cookie),
            Some(&csrf),
            "https://harbor.test",
            "poster.png",
            "image/png",
            PNG.to_vec(),
        ))
        .await
        .unwrap();
    assert_eq!(movie_poster.status(), StatusCode::OK);
    let movie = movie::Entity::find_by_id(movie.id)
        .one(&db)
        .await
        .unwrap()
        .unwrap();
    assert!(movie.poster_asset_id.is_some());
    assert_eq!(movie.version, 2);

    let series_poster = app
        .clone()
        .oneshot(multipart_file_request(
            format!("/api/admin/media/series/{}/poster?version=1", series.id),
            Some(&cookie),
            Some(&csrf),
            "https://harbor.test",
            "poster.png",
            "image/png",
            PNG.to_vec(),
        ))
        .await
        .unwrap();
    assert_eq!(series_poster.status(), StatusCode::OK);
    let series_poster_body: Value = serde_json::from_slice(
        &series_poster
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes(),
    )
    .unwrap();
    assert_eq!(series_poster_body["version"], 2);
    assert!(
        series::Entity::find_by_id(series.id)
            .one(&db)
            .await
            .unwrap()
            .unwrap()
            .poster_asset_id
            .is_some()
    );
    assert_eq!(
        series::Entity::find_by_id(series.id)
            .one(&db)
            .await
            .unwrap()
            .unwrap()
            .version,
        2
    );

    let episode_video = app
        .oneshot(multipart_request(
            format!("/api/admin/media/episodes/{}/video?version=1", episode.id),
            Some(&cookie),
            Some(&csrf),
            "https://harbor.test",
        ))
        .await
        .unwrap();
    assert_eq!(episode_video.status(), StatusCode::OK);
    let episode_video_body: Value = serde_json::from_slice(
        &episode_video
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes(),
    )
    .unwrap();
    assert_eq!(episode_video_body["version"], 2);
    assert_eq!(episode_video_body["series_version"], 3);
    assert!(
        episode::Entity::find_by_id(episode.id)
            .one(&db)
            .await
            .unwrap()
            .unwrap()
            .video_asset_id
            .is_some()
    );
    assert_eq!(
        episode::Entity::find_by_id(episode.id)
            .one(&db)
            .await
            .unwrap()
            .unwrap()
            .version,
        2
    );
    assert_eq!(
        series::Entity::find_by_id(series.id)
            .one(&db)
            .await
            .unwrap()
            .unwrap()
            .version,
        3
    );
}

// Catches treating an archived series as a blanket media freeze instead of applying the owning
// series/episode entity's own editability rule.
#[tokio::test]
/// 验证归档剧集海报只读但草稿单集视频仍可编辑。
async fn archived_series_poster_stays_read_only_while_draft_episode_video_is_editable() {
    let db = database().await;
    let root = TempRoot::new();
    let series = series::ActiveModel {
        id: Set(Uuid::new_v4()),
        name: Set("Archived series".into()),
        synopsis: Set(String::new()),
        status: Set("archived".into()),
        version: Set(1),
        ..Default::default()
    }
    .insert(&db)
    .await
    .unwrap();
    let season = season::ActiveModel {
        id: Set(Uuid::new_v4()),
        series_id: Set(series.id),
        number: Set(1),
        name: Set(None),
    }
    .insert(&db)
    .await
    .unwrap();
    let episode = episode::ActiveModel {
        id: Set(Uuid::new_v4()),
        season_id: Set(season.id),
        number: Set(1),
        name: Set("Draft episode".into()),
        status: Set("draft".into()),
        version: Set(1),
        ..Default::default()
    }
    .insert(&db)
    .await
    .unwrap();
    let app = app::build(db.clone(), &config(root.as_ref()))
        .await
        .unwrap();
    let (cookie, csrf) = credentials(&app).await;

    let poster = app
        .clone()
        .oneshot(multipart_file_request(
            format!("/api/admin/media/series/{}/poster?version=1", series.id),
            Some(&cookie),
            Some(&csrf),
            "https://harbor.test",
            "poster.png",
            "image/png",
            PNG.to_vec(),
        ))
        .await
        .unwrap();
    assert_eq!(poster.status(), StatusCode::CONFLICT);

    let video = app
        .oneshot(multipart_request(
            format!("/api/admin/media/episodes/{}/video?version=1", episode.id),
            Some(&cookie),
            Some(&csrf),
            "https://harbor.test",
        ))
        .await
        .unwrap();
    assert_eq!(video.status(), StatusCode::OK);
    let video: Value =
        serde_json::from_slice(&video.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(video["version"], 2);
    assert_eq!(video["series_version"], 2);
    assert_eq!(
        series::Entity::find_by_id(series.id)
            .one(&db)
            .await
            .unwrap()
            .unwrap()
            .status,
        "archived"
    );
}

// Catches disabling Axum's body limit and accepting unbounded multipart metadata/extra fields.
#[tokio::test]
/// 验证 multipart 元数据有界且必须恰有一个文件字段。
async fn multipart_request_bounds_metadata_and_requires_exactly_one_file_field() {
    let db = database().await;
    let root = TempRoot::new();
    let app = app::build(db.clone(), &config(root.as_ref()))
        .await
        .unwrap();
    let (cookie, csrf) = credentials(&app).await;
    let boundary = "bounded-boundary";

    // 给协议用例附加有效大小，让元数据、请求上限和字段数量分别决定结果。
    let protocol_request =
        |path: String, cookie: &str, csrf: &str, boundary: &str, body: Vec<u8>| {
            let mut request = raw_multipart_request(path, cookie, csrf, boundary, body);
            request
                .headers_mut()
                .insert("x-media-byte-size", valid_mp4().len().into());
            request
        };
    let movie = draft_movie(&db, None).await;
    let mut oversized_preamble = vec![b'x'; 70 * 1024];
    oversized_preamble.extend_from_slice(
        format!("\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"movie.mp4\"\r\nContent-Type: video/mp4\r\n\r\n").as_bytes(),
    );
    oversized_preamble.extend_from_slice(&valid_mp4());
    oversized_preamble.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    let response = app
        .clone()
        .oneshot(protocol_request(
            format!("/api/admin/media/movies/{}/video?version=1", movie.id),
            &cookie,
            &csrf,
            boundary,
            oversized_preamble,
        ))
        .await
        .unwrap();
    assert!(matches!(
        response.status(),
        StatusCode::BAD_REQUEST | StatusCode::PAYLOAD_TOO_LARGE
    ));

    let movie = draft_movie(&db, None).await;
    let long_name = format!("{}.mp4", "a".repeat(300));
    let mut oversized_filename = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{long_name}\"\r\nContent-Type: video/mp4\r\n\r\n"
    ).into_bytes();
    oversized_filename.extend_from_slice(&valid_mp4());
    oversized_filename.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    let response = app
        .clone()
        .oneshot(protocol_request(
            format!("/api/admin/media/movies/{}/video?version=1", movie.id),
            &cookie,
            &csrf,
            boundary,
            oversized_filename,
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);

    let movie = draft_movie(&db, None).await;
    let mut multiple = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"movie.mp4\"\r\nContent-Type: video/mp4\r\n\r\n"
    ).into_bytes();
    multiple.extend_from_slice(&valid_mp4());
    multiple.extend_from_slice(
        format!("\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"extra\"\r\n\r\nignored\r\n--{boundary}--\r\n").as_bytes(),
    );
    let response = app
        .clone()
        .oneshot(protocol_request(
            format!("/api/admin/media/movies/{}/video?version=1", movie.id),
            &cookie,
            &csrf,
            boundary,
            multiple,
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let movie = movie::Entity::find_by_id(movie.id)
        .one(&db)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(movie.video_asset_id, None);
}

// Catches registering media outside the callback transaction or swallowing registration failures.
#[tokio::test]
/// 验证新资产注册回调失败时回滚记录并清理文件。
async fn new_asset_registration_callback_failure_rolls_back_asset_and_file() {
    let db = database().await;
    let root = TempRoot::new();
    let storage = LocalMediaStorage::initialize(&root.0).await.unwrap();
    let result = movie_harbor_api::media::upload::store_new_asset_with_registration(
        &db,
        &storage,
        MediaKind::Poster,
        "poster.png",
        "image/png",
        &policy(1024),
        Chunks::new([PNG]).0,
        // 先写入调用方引用再故意报错，验证登记回调失败会一并回滚资产、引用和文件。
        |tx, asset| {
            Box::pin(async move {
                movie_harbor_api::entities::mcp_staged_poster::ActiveModel {
                    id: Set(Uuid::new_v4()),
                    token_hash: Set("registration-hash".into()),
                    principal_hash: Set("principal".into()),
                    asset_id: Set(asset.id),
                    created_at: Set(chrono::Utc::now().fixed_offset()),
                    expires_at: Set(
                        (chrono::Utc::now() + chrono::Duration::minutes(30)).fixed_offset()
                    ),
                }
                .insert(tx)
                .await?;
                Err(MediaError::Multipart("registration rejected".into()))
            })
        },
    )
    .await;
    assert!(matches!(result, Err(MediaError::Multipart(_))));
    assert!(
        media_asset::Entity::find()
            .all(&db)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        movie_harbor_api::entities::mcp_staged_poster::Entity::find()
            .all(&db)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        std::fs::read_dir(root.0.join(".incoming"))
            .unwrap()
            .next()
            .is_none()
    );
    assert!(
        std::fs::read_dir(root.0.join("poster"))
            .unwrap()
            .all(|entry| std::fs::read_dir(entry.unwrap().path())
                .unwrap()
                .next()
                .is_none())
    );
}

/// 在资产注册提交后注入故障以检验恢复行为。
struct FailRegisteredCommit;
impl StorageHooks for FailRegisteredCommit {
    /// 在数据库提交事件后返回错误，模拟提交成功但后续通知失败。
    fn on_event(&self, event: &StorageEvent) -> std::io::Result<()> {
        if matches!(event, StorageEvent::DatabaseCommitted(_)) {
            return Err(std::io::Error::other("injected post-commit failure"));
        }
        Ok(())
    }
}
// Catches dropping a committed registration's file or removing an uncommitted registration's recovery evidence.
#[tokio::test]
/// 验证原子注册保留已提交的恢复状态并清理取消的注册。
async fn atomic_registration_preserves_committed_recovery_and_cleans_cancelled_registration() {
    let db = database().await;
    let root = TempRoot::new();
    let storage =
        LocalMediaStorage::initialize_with_hooks(root.as_ref(), Arc::new(FailRegisteredCommit))
            .await
            .unwrap();
    let result = movie_harbor_api::media::upload::store_new_asset_with_registration(
        &db,
        &storage,
        MediaKind::Poster,
        "poster.png",
        "image/png",
        &policy(1024),
        Chunks::new([PNG]).0,
        // 同事务登记暂存令牌，随后注入提交后故障，确认恢复依据持久引用保留已提交文件。
        |tx, asset| {
            Box::pin(async move {
                movie_harbor_api::entities::mcp_staged_poster::ActiveModel {
                    id: Set(Uuid::new_v4()),
                    token_hash: Set("committed-token".into()),
                    principal_hash: Set("principal".into()),
                    asset_id: Set(asset.id),
                    created_at: Set(chrono::Utc::now().fixed_offset()),
                    expires_at: Set(
                        (chrono::Utc::now() + chrono::Duration::minutes(30)).fixed_offset()
                    ),
                }
                .insert(tx)
                .await?;
                Ok(())
            })
        },
    )
    .await;
    assert!(matches!(result, Err(MediaError::Io(_))));
    let asset = media_asset::Entity::find().one(&db).await.unwrap().unwrap();
    let row = movie_harbor_api::entities::mcp_staged_poster::Entity::find()
        .one(&db)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.asset_id, asset.id);
    assert!(root.as_ref().join(&asset.storage_key).is_file());
    assert!(std::fs::read_dir(root.as_ref().join(".incoming")).unwrap().any(|entry|entry.unwrap().path().extension()==Some(std::ffi::OsStr::new("pending"))));
    movie_harbor_api::media::upload::recover_stale_uploads(&db, &storage, Duration::ZERO)
        .await
        .unwrap();
    assert!(root.as_ref().join(&asset.storage_key).is_file());
    assert!(
        std::fs::read_dir(root.as_ref().join(".incoming"))
            .unwrap()
            .next()
            .is_none()
    );

    let root2 = TempRoot::new();
    let storage2 = LocalMediaStorage::initialize(root2.as_ref()).await.unwrap();
    let entered = Arc::new(tokio::sync::Notify::new());
    let signal = entered.clone();
    let task_db = db.clone();
    let task_storage = storage2.clone();
    // 第二次登记停在未提交的回调内，外层收到通知后取消任务并验证重启恢复清理遗留文件。
    let task = tokio::spawn(async move {
        movie_harbor_api::media::upload::store_new_asset_with_registration(
            &task_db,
            &task_storage,
            MediaKind::Poster,
            "cancelled.png",
            "image/png",
            &policy(1024),
            Chunks::new([PNG]).0,
            // 先建立未提交引用再通知外层取消；暂停点确保不会把已提交登记误当作取消回滚。
            move |tx, asset| {
                Box::pin(async move {
                    movie_harbor_api::entities::mcp_staged_poster::ActiveModel {
                        id: Set(Uuid::new_v4()),
                        token_hash: Set("cancelled-token".into()),
                        principal_hash: Set("principal".into()),
                        asset_id: Set(asset.id),
                        created_at: Set(chrono::Utc::now().fixed_offset()),
                        expires_at: Set(
                            (chrono::Utc::now() + chrono::Duration::minutes(30)).fixed_offset()
                        ),
                    }
                    .insert(tx)
                    .await?;
                    // 登记仍处于事务中：通知外层已抵达取消点，再暂停以保持事务未提交。
                    signal.notify_one();
                    std::future::pending::<Result<(), MediaError>>().await
                })
            },
        )
        .await
    });
    // 等待回调通知后再取消，确保测试覆盖已写入登记记录但尚未提交的窗口。
    tokio::time::timeout(Duration::from_secs(5), entered.notified())
        .await
        .unwrap();
    // 等待任务取消完成并释放其持有的资源，再让恢复扫描处理未提交的数据。
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    movie_harbor_api::media::upload::recover_stale_uploads(&db, &storage2, Duration::ZERO)
        .await
        .unwrap();
    assert!(
        std::fs::read_dir(root2.as_ref().join(".incoming"))
            .unwrap()
            .next()
            .is_none()
    );
    assert!(
        std::fs::read_dir(root2.as_ref().join("poster"))
            .unwrap()
            .all(|entry| std::fs::read_dir(entry.unwrap().path())
                .unwrap()
                .next()
                .is_none())
    );
    assert_eq!(media_asset::Entity::find().all(&db).await.unwrap().len(), 1);
    assert_eq!(
        movie_harbor_api::entities::mcp_staged_poster::Entity::find()
            .all(&db)
            .await
            .unwrap()
            .len(),
        1
    );
}

// A real deferred PostgreSQL failure exercises COMMIT Err; recovery is then tested with both final DB states.
#[tokio::test]
/// 验证注册提交结果未知时保留待处理文件直至数据库状态恢复。
async fn registration_commit_unknown_retains_pending_file_until_database_state_recovery() {
    for final_asset_exists in [false, true] {
        let db = database().await;
        let root = TempRoot::new();
        let storage = LocalMediaStorage::initialize(root.as_ref()).await.unwrap();
        db.execute_unprepared("CREATE FUNCTION reject_registration_commit() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'injected commit failure'; END $$; CREATE CONSTRAINT TRIGGER reject_registration_commit AFTER INSERT ON mcp_staged_poster DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION reject_registration_commit()").await.unwrap();
        // 延迟触发器在 COMMIT 而非插入时失败；捕获资产用于模拟两种最终状态。
        let observed = Arc::new(Mutex::new(None::<media_asset::Model>));
        let capture = observed.clone();
        let result = movie_harbor_api::media::upload::store_new_asset_with_registration(
            &db,
            &storage,
            MediaKind::Poster,
            "poster.png",
            "image/png",
            &policy(1024),
            Chunks::new([PNG]).0,
            // 保存本次资产身份并写入引用，供后续提交结果未知时对照数据库状态检查恢复取舍。
            move |tx, asset| {
                Box::pin(async move {
                    *capture.lock().unwrap() = Some(asset.clone());
                    movie_harbor_api::entities::mcp_staged_poster::ActiveModel {
                        id: Set(Uuid::new_v4()),
                        token_hash: Set("unknown-commit-token".into()),
                        principal_hash: Set("principal".into()),
                        asset_id: Set(asset.id),
                        created_at: Set(chrono::Utc::now().fixed_offset()),
                        expires_at: Set(
                            (chrono::Utc::now() + chrono::Duration::minutes(30)).fixed_offset()
                        ),
                    }
                    .insert(tx)
                    .await?;
                    Ok(())
                })
            },
        )
        .await;
        // 提交报错时先保留新文件与 pending 标记，不能根据当前查询擅自清理。
        assert!(matches!(result, Err(MediaError::Database(_))));
        let asset = observed.lock().unwrap().take().unwrap();
        assert!(
            root.as_ref().join(&asset.storage_key).is_file(),
            "COMMIT Err must retain the uploaded file even if a fresh SELECT finds no asset"
        );
        assert!(
            std::fs::read_dir(root.as_ref().join(".incoming"))
                .unwrap()
                .any(|entry| entry.unwrap().path().extension()
                    == Some(std::ffi::OsStr::new("pending")))
        );
        assert!(
            media_asset::Entity::find_by_id(asset.id)
                .one(&db)
                .await
                .unwrap()
                .is_none()
        );
        db.execute_unprepared("DROP TRIGGER reject_registration_commit ON mcp_staged_poster")
            .await
            .unwrap();
        if final_asset_exists {
            // 手动重插资产和暂存记录，模拟客户端看到错误后事务实际上已提交。
            asset.clone().into_active_model().insert(&db).await.unwrap();
            movie_harbor_api::entities::mcp_staged_poster::ActiveModel {
                id:Set(Uuid::new_v4()), token_hash:Set("unknown-commit-token".into()), principal_hash:Set("principal".into()), asset_id:Set(asset.id),
                created_at:Set(chrono::Utc::now().fixed_offset()), expires_at:Set((chrono::Utc::now()+chrono::Duration::minutes(30)).fixed_offset()),
            }.insert(&db).await.unwrap();
        }
        // 按最终资产引用保留或删除文件；两种情况下都应清除已处理的 pending 标记。
        movie_harbor_api::media::upload::recover_stale_uploads(&db, &storage, Duration::ZERO)
            .await
            .unwrap();
        assert_eq!(
            root.as_ref().join(&asset.storage_key).is_file(),
            final_asset_exists
        );
        assert!(
            std::fs::read_dir(root.as_ref().join(".incoming"))
                .unwrap()
                .next()
                .is_none()
        );
        if final_asset_exists {
            assert_eq!(
                std::fs::read(root.as_ref().join(&asset.storage_key)).unwrap(),
                PNG
            );
        }
    }
}

/// 为上传容量测试安装真实认证及媒体路由，并注入受控卷容量。
async fn capacity_router(
    db: &DatabaseConnection,
    root: &TempRoot,
    reader: Arc<dyn StorageCapacityReader>,
    hooks: Arc<dyn StorageHooks>,
) -> Router {
    let config = config(root.as_ref());
    let storage =
        LocalMediaStorage::initialize_with_hooks_and_capacity_reader(root.as_ref(), hooks, reader)
            .await
            .unwrap();
    media_test_router(db, &config, storage).await
}

/// 让真实的认证、内容和媒体路由共用同一个可观察的存储，便于核对并发及持久化边界。
async fn media_test_router(
    db: &DatabaseConnection,
    config: &Config,
    storage: LocalMediaStorage,
) -> Router {
    use movie_harbor_api::{auth, media, movies, series};
    auth::initialize(db, config).await.unwrap();
    let auth = auth::AuthState {
        db: db.clone(),
        cookie_secure: true,
        origin_policy: auth::csrf::OriginPolicy::new(config.validated_origin().unwrap(), false),
        trust_proxy_headers: false,
        trusted_proxy_secret_digest: None,
        mcp_api_key_digest: config.mcp_api_key_digest.clone(),
        limits: Default::default(),
        password_work: Arc::new(tokio::sync::Semaphore::new(2)),
    };
    auth::routes::router(auth.clone())
        .merge(movies::routes::router(
            auth.clone(),
            storage.clone(),
            config.allowed_video_mime_types.clone(),
        ))
        .merge(series::routes::router(
            auth.clone(),
            storage.clone(),
            config.allowed_video_mime_types.clone(),
        ))
        .merge(media::routes::router(auth, storage, policy(config.max_upload_bytes)).unwrap())
}

/// 在拒绝场景中记录首个正文帧的读取，验证错误码和安全响应。
async fn capacity_rejection(
    app: &Router,
    request: Request<Body>,
    code: &str,
    status: StatusCode,
    should_read: bool,
) {
    let consumed = Arc::new(AtomicBool::new(false));
    let polled = consumed.clone();
    let request = request.map(|body| {
        Body::new(body.map_frame(move |frame| {
            polled.store(true, Ordering::SeqCst);
            frame
        }))
    });
    let response = app.clone().oneshot(request).await.unwrap();
    let actual_status = response.status();
    let body: Value =
        serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(body["code"], code, "{body}");
    assert_eq!(actual_status, status);
    assert_eq!(consumed.load(Ordering::SeqCst), should_read);
    assert!(!body.to_string().contains("/"));
}

/// 验证两个视频入口都在消费正文前拒绝无效声明及无法满足的容量。
#[tokio::test]
async fn capacity_routes_reject_before_polling_the_body() {
    let db = database().await;
    let root = TempRoot::new();
    let available = 10 * 1024 * 1024 * 1024 + 9;
    for fail in [false, true] {
        let app = capacity_router(
            &db,
            &root,
            Arc::new(FixedCapacityReader {
                capacity: StorageCapacity {
                    total_bytes: available,
                    available_bytes: available,
                },
                fail,
            }),
            Arc::new(RecordingHooks::default()),
        )
        .await;
        let (cookie, csrf) = credentials(&app).await;
        for kind in ["movies", "episodes"] {
            let path = format!("/api/admin/media/{kind}/{}/video?version=1", Uuid::new_v4());
            // 读取正文将给出媒体格式错误，计数器独立证明提前拒绝。
            let make_request =
                || raw_multipart_request(path.clone(), &cookie, &csrf, "bound", vec![1, 2, 3]);
            for values in [
                vec![],
                vec!["1", "1"],
                vec![""],
                vec![" 1"],
                vec!["+1"],
                vec!["-1"],
                vec!["01"],
                vec!["18446744073709551616"],
            ] {
                let mut request = make_request();
                for value in values {
                    request
                        .headers_mut()
                        .append("x-media-byte-size", value.parse().unwrap());
                }
                capacity_rejection(
                    &app,
                    request,
                    "declared_size_invalid",
                    StatusCode::BAD_REQUEST,
                    false,
                )
                .await;
            }
            for size in ["10", "18446744073709551615"] {
                let mut request = make_request();
                request
                    .headers_mut()
                    .insert("x-media-byte-size", size.parse().unwrap());
                let (code, status) = if fail {
                    (
                        "storage_capacity_unavailable",
                        StatusCode::SERVICE_UNAVAILABLE,
                    )
                } else {
                    ("storage_space_low", StatusCode::INSUFFICIENT_STORAGE)
                };
                capacity_rejection(&app, request, code, status, false).await;
            }
        }
        assert_eq!(count_files(root.as_ref()), 0);
    }
}

/// 用文件落盘事件改变下一次可用量，验证并发上传在同一锁内依次复核。
struct UploadCapacityProbe {
    available: u64,
    promoted: AtomicBool,
    reads: AtomicUsize,
}

impl StorageHooks for UploadCapacityProbe {
    /// 首次正式提升后记录占用，确保第二次容量判断反映真实写入顺序。
    fn on_event(&self, event: &StorageEvent) -> std::io::Result<()> {
        if matches!(event, StorageEvent::Promoted(_)) {
            self.promoted.store(true, Ordering::SeqCst);
        }
        Ok(())
    }
}

impl StorageCapacityReader for UploadCapacityProbe {
    /// 返回当前容量；旧快照会让第二个请求也通过门槛。
    fn read(&self, _: BorrowedFd<'_>) -> std::io::Result<StorageCapacity> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        Ok(StorageCapacity {
            total_bytes: self.available,
            available_bytes: if self.promoted.load(Ordering::SeqCst) {
                self.available - 1
            } else {
                self.available
            },
        })
    }
}

/// 检查恰等门槛的上传能成功，并发的下一次在第一个文件落盘后重新采样。
#[tokio::test]
async fn capacity_serializes_uploads_and_allows_exact_fit() {
    let db = database().await;
    let root = TempRoot::new();
    let probe = Arc::new(UploadCapacityProbe {
        available: 10 * 1024 * 1024 * 1024 + valid_mp4().len() as u64,
        promoted: AtomicBool::new(false),
        reads: AtomicUsize::new(0),
    });
    let app = capacity_router(&db, &root, probe.clone(), probe.clone()).await;
    let (cookie, csrf) = credentials(&app).await;
    let first = draft_movie(&db, None).await;
    let second = draft_movie(&db, None).await;
    let request = |id| {
        multipart_request(
            format!("/api/admin/media/movies/{id}/video?version=1"),
            Some(&cookie),
            Some(&csrf),
            "https://harbor.test",
        )
    };
    let (a, b) = tokio::join!(
        app.clone().oneshot(request(first.id)),
        app.oneshot(request(second.id))
    );
    let mut statuses = [a.unwrap().status(), b.unwrap().status()];
    statuses.sort();
    assert_eq!(statuses, [StatusCode::OK, StatusCode::INSUFFICIENT_STORAGE]);
    assert_eq!(probe.reads.load(Ordering::SeqCst), 2);
    assert_eq!(count_files(root.as_ref()), 1);
}

/// 检查声明过大、过小、空间不足和实际 ENOSPC 均不替换旧文件或推进版本。
#[tokio::test]
async fn capacity_failed_replacements_preserve_asset_and_version() {
    let db = database().await;
    let root = TempRoot::new();
    let hooks = Arc::new(FullDiskHook(AtomicBool::new(false)));
    let app = capacity_router(
        &db,
        &root,
        Arc::new(FixedCapacityReader {
            capacity: StorageCapacity {
                total_bytes: u64::MAX,
                available_bytes: u64::MAX,
            },
            fail: false,
        }),
        hooks.clone(),
    )
    .await;
    let (cookie, csrf) = credentials(&app).await;
    let movie = draft_movie(&db, None).await;
    let request = |version| {
        multipart_request(
            format!(
                "/api/admin/media/movies/{}/video?version={version}",
                movie.id
            ),
            Some(&cookie),
            Some(&csrf),
            "https://harbor.test",
        )
    };
    assert_eq!(
        app.clone().oneshot(request(1)).await.unwrap().status(),
        StatusCode::OK
    );
    let saved = movie::Entity::find_by_id(movie.id)
        .one(&db)
        .await
        .unwrap()
        .unwrap();
    let asset = media_asset::Entity::find_by_id(saved.video_asset_id.unwrap())
        .one(&db)
        .await
        .unwrap()
        .unwrap();
    let len = valid_mp4().len();
    for size in [len - 1, len + 1] {
        let mut request = request(2);
        request
            .headers_mut()
            .insert("x-media-byte-size", size.into());
        capacity_rejection(
            &app,
            request,
            "declared_size_mismatch",
            StatusCode::BAD_REQUEST,
            true,
        )
        .await;
    }
    let mut overflow = request(2);
    overflow
        .headers_mut()
        .insert("x-media-byte-size", u64::MAX.into());
    capacity_rejection(
        &app,
        overflow,
        "storage_space_low",
        StatusCode::INSUFFICIENT_STORAGE,
        false,
    )
    .await;
    hooks.0.store(true, Ordering::SeqCst);
    capacity_rejection(
        &app,
        request(2),
        "storage_space_low",
        StatusCode::INSUFFICIENT_STORAGE,
        true,
    )
    .await;
    assert_eq!(
        movie::Entity::find_by_id(movie.id)
            .one(&db)
            .await
            .unwrap()
            .unwrap(),
        saved
    );
    assert_eq!(
        media_asset::Entity::find().all(&db).await.unwrap(),
        vec![asset.clone()]
    );
    assert_eq!(
        std::fs::read(root.as_ref().join(asset.storage_key)).unwrap(),
        valid_mp4()
    );
    assert_eq!(count_files(root.as_ref()), 1);
}

/// 模拟预检通过后卷被外部写满，仅在测试指定的上传中生效。
struct FullDiskHook(AtomicBool);
impl StorageHooks for FullDiskHook {
    /// 文件同步阶段返回系统无空间错误，检查客户端得到稳定容量错误。
    fn on_event(&self, event: &StorageEvent) -> std::io::Result<()> {
        if self.0.load(Ordering::SeqCst) && matches!(event, StorageEvent::FileSynced(_)) {
            return Err(std::io::Error::from(rustix::io::Errno::NOSPC));
        }
        Ok(())
    }
}

/// 验证第一块超过声明时立刻停止拉取，失败后清空已写入的临时数据。
#[tokio::test]
async fn capacity_stream_aborts_on_first_excess_chunk() {
    let root = TempRoot::new();
    let storage = LocalMediaStorage::initialize_with_hooks_and_capacity_reader(
        root.as_ref(),
        Arc::new(RecordingHooks::default()),
        Arc::new(FixedCapacityReader {
            capacity: StorageCapacity {
                total_bytes: 20 * 1024 * 1024 * 1024,
                available_bytes: 20 * 1024 * 1024 * 1024,
            },
            fail: false,
        }),
    )
    .await
    .unwrap();
    let (mut source, polls) = Chunks::new([&b"a"[..], &b"bc"[..], &b"never"[..]]);
    // 允许首块落盘，第二块使累计大小超过声明；第三块若被读取说明拒绝过晚。
    source.declaration_override = Some(2);
    let result = storage
        .store(
            Uuid::new_v4(),
            MediaKind::Video,
            "movie.mp4",
            "video/mp4",
            &policy(4096),
            source,
        )
        .await;
    assert!(matches!(result, Err(MediaError::DeclaredSizeMismatch)));
    assert_eq!(polls.load(Ordering::SeqCst), 2);
    assert_eq!(count_files(root.as_ref()), 0);
}

/// 验证内部视频存储、独立登记和替换入口对无声明的数据源也在读取前拒绝。
#[tokio::test]
async fn capacity_internal_video_requires_size() {
    let db = database().await;
    let root = TempRoot::new();
    let storage = LocalMediaStorage::initialize(root.as_ref()).await.unwrap();
    let movie = draft_movie(&db, None).await;
    for call in 0..3 {
        let source = UndeclaredChunks(Chunks::bytes(valid_mp4()).0);
        let polls = source.0.polls.clone();
        let p = policy(4096);
        let result = match call {
            0 => storage
                .store(
                    Uuid::new_v4(),
                    MediaKind::Video,
                    "v.mp4",
                    "video/mp4",
                    &p,
                    source,
                )
                .await
                .map(drop),
            1 => store_new_asset(
                &db,
                &storage,
                MediaKind::Video,
                "v.mp4",
                "video/mp4",
                &p,
                source,
            )
            .await
            .map(drop),
            _ => replace_attachment(
                &db,
                &storage,
                AttachmentTarget::MovieVideo {
                    id: movie.id,
                    version: 1,
                },
                "v.mp4",
                "video/mp4",
                &p,
                source,
            )
            .await
            .map(drop),
        };
        assert!(matches!(result, Err(MediaError::DeclaredSizeInvalid)));
        assert_eq!(polls.load(Ordering::SeqCst), 0);
    }
}

/// 只提供流的旧调用方，用于检查缺少已知文件大小的内部入口。
struct UndeclaredChunks(Chunks);
impl ChunkSource for UndeclaredChunks {
    /// 存储如尝试读取，则实际产生数据并计入轮询。
    fn next_chunk(
        &mut self,
    ) -> Pin<Box<dyn Future<Output = Result<Option<Bytes>, MediaError>> + Send + '_>> {
        self.0.next_chunk()
    }
}

/// 在创建替换清单时模拟空间耗尽，确认数据库回滚后再返回容量错误。
#[tokio::test]
async fn capacity_old_asset_manifest_full_keeps_original() {
    let db = database().await;
    let root = TempRoot::new();
    let hooks = Arc::new(ManifestFullHook(AtomicBool::new(false)));
    let app = capacity_router(
        &db,
        &root,
        Arc::new(FixedCapacityReader {
            capacity: StorageCapacity {
                total_bytes: 20 << 30,
                available_bytes: 20 << 30,
            },
            fail: false,
        }),
        hooks.clone(),
    )
    .await;
    let (cookie, csrf) = credentials(&app).await;
    let movie = draft_movie(&db, None).await;
    let request = |version| {
        multipart_request(
            format!(
                "/api/admin/media/movies/{}/video?version={version}",
                movie.id
            ),
            Some(&cookie),
            Some(&csrf),
            "https://harbor.test",
        )
    };
    assert_eq!(
        app.clone().oneshot(request(1)).await.unwrap().status(),
        StatusCode::OK
    );
    let saved = movie::Entity::find_by_id(movie.id)
        .one(&db)
        .await
        .unwrap()
        .unwrap();
    hooks.0.store(true, Ordering::SeqCst);
    capacity_rejection(
        &app,
        request(2),
        "storage_space_low",
        StatusCode::INSUFFICIENT_STORAGE,
        true,
    )
    .await;
    let asset = media_asset::Entity::find_by_id(saved.video_asset_id.unwrap())
        .one(&db)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        movie::Entity::find_by_id(movie.id)
            .one(&db)
            .await
            .unwrap()
            .unwrap(),
        saved
    );
    assert_eq!(
        std::fs::read(root.as_ref().join(asset.storage_key)).unwrap(),
        valid_mp4()
    );
    assert_eq!(count_files(root.as_ref()), 1);
}

/// 为旧媒体暂存阶段注入独立的无空间错误。
struct ManifestFullHook(AtomicBool);
impl StorageHooks for ManifestFullHook {
    /// 清单操作阶段写满磁盘并返回真实的系统错误种类。
    fn on_event(&self, event: &StorageEvent) -> std::io::Result<()> {
        if self.0.load(Ordering::SeqCst) && matches!(event, StorageEvent::BeforeRemovalManifest) {
            return Err(std::io::Error::from(rustix::io::Errno::NOSPC));
        }
        Ok(())
    }
}

/// 在正式视频提升时模拟容量耗尽，并记录该时刻已持久化的回滚目标。
struct FullAfterPromotion {
    promoted: AtomicBool,
    deny_cleanup: AtomicBool,
    root: PathBuf,
    fail: AtomicBool,
    reserved: AtomicBool,
}
impl StorageHooks for FullAfterPromotion {
    /// 正式文件首次落盘后确认隔离位置已存在，再返回系统空间耗尽错误。
    fn on_event(&self, event: &StorageEvent) -> std::io::Result<()> {
        if let StorageEvent::Promoted(key) = event
            && self.fail.load(Ordering::SeqCst)
        {
            let stem = Path::new(key).file_stem().unwrap().to_str().unwrap();
            self.reserved.store(
                self.root
                    .join(".quarantine")
                    .join(format!("{stem}.hold"))
                    .is_file(),
                Ordering::SeqCst,
            );
            self.promoted.store(true, Ordering::SeqCst);
        }
        if matches!(event, StorageEvent::BeforeDirectorySync(label) if label.starts_with("video/"))
            && self.promoted.swap(false, Ordering::SeqCst)
        {
            return Err(std::io::Error::from(rustix::io::Errno::NOSPC));
        }
        if self.fail.load(Ordering::SeqCst) && matches!(event, StorageEvent::BeforeQuarantineClaim)
        {
            return Err(std::io::Error::from(rustix::io::Errno::NOSPC));
        }
        // 持续拒绝隔离移动时只能报告可恢复失败；凭证与视频必须仍可由新实例恢复。
        if self.deny_cleanup.load(Ordering::SeqCst)
            && matches!(event, StorageEvent::BeforeUnlink(_))
        {
            return Err(std::io::Error::from(rustix::io::Errno::NOSPC));
        }
        Ok(())
    }
}

/// 验证新视频提升后遇到 ENOSPC 时使用预留隔离位置回滚，旧槽位保持原样。
#[tokio::test]
async fn capacity_post_promotion_full_uses_prepared_rollback_slot() {
    let db = database().await;
    let root = TempRoot::new();
    let hooks = Arc::new(FullAfterPromotion {
        promoted: AtomicBool::new(false),
        deny_cleanup: AtomicBool::new(false),
        root: root.as_ref().into(),
        fail: AtomicBool::new(false),
        reserved: AtomicBool::new(false),
    });
    let app = capacity_router(
        &db,
        &root,
        Arc::new(FixedCapacityReader {
            capacity: StorageCapacity {
                total_bytes: 20 << 30,
                available_bytes: 20 << 30,
            },
            fail: false,
        }),
        hooks.clone(),
    )
    .await;
    let (cookie, csrf) = credentials(&app).await;
    let movie = draft_movie(&db, None).await;
    let request = |version| {
        multipart_request(
            format!(
                "/api/admin/media/movies/{}/video?version={version}",
                movie.id
            ),
            Some(&cookie),
            Some(&csrf),
            "https://harbor.test",
        )
    };
    assert_eq!(
        app.clone().oneshot(request(1)).await.unwrap().status(),
        StatusCode::OK
    );
    let saved = movie::Entity::find_by_id(movie.id)
        .one(&db)
        .await
        .unwrap()
        .unwrap();
    hooks.fail.store(true, Ordering::SeqCst);
    capacity_rejection(
        &app,
        request(2),
        "storage_space_low",
        StatusCode::INSUFFICIENT_STORAGE,
        true,
    )
    .await;
    assert!(hooks.reserved.load(Ordering::SeqCst));
    assert_eq!(
        movie::Entity::find_by_id(movie.id)
            .one(&db)
            .await
            .unwrap()
            .unwrap(),
        saved
    );
    assert_eq!(count_files(root.as_ref()), 1);
    hooks.deny_cleanup.store(true, Ordering::SeqCst);
    capacity_rejection(
        &app,
        request(2),
        "media_replace_failed",
        StatusCode::INTERNAL_SERVER_ERROR,
        true,
    )
    .await;
    assert!(count_files(root.as_ref()) > 1);
    // 独立启动实例在磁盘恢复正常后收拢未注册的视频与凭证。
    let recovered = LocalMediaStorage::initialize(root.as_ref()).await.unwrap();
    movie_harbor_api::media::upload::recover_stale_uploads(&db, &recovered, Duration::ZERO)
        .await
        .unwrap();
    assert_eq!(count_files(root.as_ref()), 1);
    assert_eq!(
        movie::Entity::find_by_id(movie.id)
            .one(&db)
            .await
            .unwrap()
            .unwrap(),
        saved
    );
}

/// 在单集正式改名后的指定目录同步注入错误，并在两次回滚摘要核对之间建立屏障。
struct PausePromotionRollback {
    sync_directory: &'static str,
    sync_error: rustix::io::Errno,
    deny_cleanup: bool,
    armed: AtomicBool,
    renamed: AtomicBool,
    entered: tokio::sync::Notify,
    resume: Mutex<Option<std::sync::mpsc::Receiver<()>>>,
}

impl StorageHooks for PausePromotionRollback {
    /// 仅对已改名的替换注入一次同步失败，第一次隔离原件前让另一连接实际尝试加锁。
    fn on_event(&self, event: &StorageEvent) -> std::io::Result<()> {
        if !self.armed.load(Ordering::SeqCst) {
            return Ok(());
        }
        match event {
            StorageEvent::Promoted(_) => self.renamed.store(true, Ordering::SeqCst),
            StorageEvent::BeforeDirectorySync(path)
                if path.starts_with(self.sync_directory)
                    && self.renamed.swap(false, Ordering::SeqCst) =>
            {
                return Err(self.sync_error.into());
            }
            StorageEvent::BeforeUnlink(_) => {
                if let Some(resume) = self.resume.lock().unwrap().take() {
                    self.entered.notify_one();
                    // 同步文件钩子等待时让出 Tokio 工作线程，以便另一连接的 I/O 继续推进。
                    tokio::task::block_in_place(|| resume.recv_timeout(Duration::from_secs(10)))
                        .map_err(std::io::Error::other)?;
                    // 只拒绝一次；若错误路径在析构中偷偷重试，预期保留的凭证会消失。
                    if self.deny_cleanup {
                        return Err(std::io::Error::other("injected cleanup failure"));
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }
}

/// 单集提升出错时，两次摘要扫描间数据库咨询锁和父行锁均可用，进程内媒体锁仍挡住其他上传。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn failed_episode_promotion_releases_database_locks_before_video_rollback() {
    use rustix::io::Errno;
    use sea_orm::TransactionTrait;
    for (sync_directory, sync_error, deny_cleanup) in [
        ("video/", Errno::NOSPC, false),
        (".incoming", Errno::IO, false),
        (".incoming", Errno::NOSPC, true),
    ] {
        let db = database().await;
        let root = TempRoot::new();
        let (release, receive) = std::sync::mpsc::channel();
        let hooks = Arc::new(PausePromotionRollback {
            sync_directory,
            sync_error,
            deny_cleanup,
            armed: AtomicBool::new(false),
            renamed: AtomicBool::new(false),
            entered: tokio::sync::Notify::new(),
            resume: Mutex::new(Some(receive)),
        });
        let capacity = Arc::new(UploadCapacityProbe {
            available: 20 << 30,
            promoted: AtomicBool::new(false),
            reads: AtomicUsize::new(0),
        });
        let storage = LocalMediaStorage::initialize_with_hooks_and_capacity_reader(
            root.as_ref(),
            hooks.clone(),
            capacity.clone(),
        )
        .await
        .unwrap();
        let app = media_test_router(&db, &config(root.as_ref()), storage.clone()).await;
        let (cookie, csrf) = credentials(&app).await;
        let (parent, season, episode) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        db.execute_unprepared(&format!(
            "INSERT INTO series(id,name) VALUES ('{parent}','父剧');
             INSERT INTO season(id,series_id,number) VALUES ('{season}','{parent}',1);
             INSERT INTO episode(id,season_id,number,name) VALUES ('{episode}','{season}',1,'单集')"
        ))
        .await
        .unwrap();
        let request = |version| {
            multipart_request(
                format!(
                    "/api/admin/media/episodes/{episode}/video?version={version}&series_version={version}"
                ),
                Some(&cookie),
                Some(&csrf),
                "https://harbor.test",
            )
        };
        assert_eq!(
            app.clone().oneshot(request(1)).await.unwrap().status(),
            StatusCode::OK
        );
        let before = episode::Entity::find_by_id(episode)
            .one(&db)
            .await
            .unwrap()
            .unwrap();
        let original = media_asset::Entity::find_by_id(before.video_asset_id.unwrap())
            .one(&db)
            .await
            .unwrap()
            .unwrap();
        // 即使事务已回滚，序列仍能证明是否有过新资产 INSERT 尝试。
        db.execute_unprepared("CREATE SEQUENCE attempted_insert;
            CREATE FUNCTION note_insert() RETURNS trigger LANGUAGE plpgsql AS $$
              BEGIN PERFORM nextval('attempted_insert'); RETURN NEW; END $$;
            CREATE TRIGGER note_insert BEFORE INSERT ON media_asset FOR EACH ROW EXECUTE FUNCTION note_insert()"
        ).await.unwrap();
        let witness = db.begin().await.unwrap();
        hooks.armed.store(true, Ordering::SeqCst);
        let upload = tokio::spawn(app.oneshot(request(2)));
        tokio::time::timeout(Duration::from_secs(5), hooks.entered.notified())
            .await
            .expect("未进入已提升视频的回滚");
        // 在真实事务中取同一个咨询锁并实际锁住父行。NOWAIT 避免红灯时测试和文件屏障互相等待。
        let advisory = witness.query_one(Statement::from_string(DatabaseBackend::Postgres,
            "SELECT pg_try_advisory_xact_lock(1296584018, 'media_asset'::regclass::int) AS acquired"))
            .await.unwrap().unwrap().try_get::<bool>("", "acquired").unwrap();
        let parent_locked = witness
            .query_one(Statement::from_sql_and_values(
                DatabaseBackend::Postgres,
                "SELECT id FROM series WHERE id=$1 FOR UPDATE NOWAIT",
                [parent.into()],
            ))
            .await;
        witness.rollback().await.unwrap();
        let p = policy(4096);
        let mut second = std::pin::pin!(storage.store(
            Uuid::new_v4(),
            MediaKind::Video,
            "next.mp4",
            "video/mp4",
            &p,
            Chunks::bytes(valid_mp4()).0
        ));
        let waiting_locally = futures_util::poll!(second.as_mut()).is_pending();
        let reads_during_cleanup = capacity.reads.load(Ordering::SeqCst);
        release.send(()).unwrap();
        let response = upload.await.unwrap().unwrap();
        hooks.armed.store(false, Ordering::SeqCst);
        // 屏障结束后同一个真实上传能完成；放弃独立文件后只检查本次单集替换的遗留项。
        drop(second.await.unwrap());
        assert!(
            advisory && matches!(parent_locked, Ok(Some(_))),
            "文件回滚扫描仍占用数据库锁，咨询锁可取得={advisory}，父行结果={parent_locked:?}"
        );
        assert!(waiting_locally);
        assert_eq!(
            reads_during_cleanup, 2,
            "回滚期间另一次上传已越过本地锁采样容量"
        );
        assert_eq!(capacity.reads.load(Ordering::SeqCst), 3);
        let status = response.status();
        let body: Value =
            serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes())
                .unwrap();
        if deny_cleanup {
            assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
            assert_eq!(body["code"], "media_replace_failed");
            assert_eq!(count_files(&root.as_ref().join(".incoming")), 1);
            assert_eq!(count_files(&root.as_ref().join(".quarantine")), 1);
            assert_eq!(count_files(&root.as_ref().join("video")), 2);
            movie_harbor_api::media::prepare_for_serving(&db, &storage)
                .await
                .unwrap();
        } else if sync_error == Errno::NOSPC {
            assert_eq!(status, StatusCode::INSUFFICIENT_STORAGE);
            assert_eq!(body["code"], "storage_space_low");
        } else {
            assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
            assert_eq!(body, json!({"error":"media filesystem operation failed"}));
        }
        let attempted = db
            .query_one(Statement::from_string(
                DatabaseBackend::Postgres,
                "SELECT is_called FROM attempted_insert",
            ))
            .await
            .unwrap()
            .unwrap();
        assert!(!attempted.try_get::<bool>("", "is_called").unwrap());
        assert_eq!(
            episode::Entity::find_by_id(episode)
                .one(&db)
                .await
                .unwrap()
                .unwrap(),
            before
        );
        assert_eq!(
            series::Entity::find_by_id(parent)
                .one(&db)
                .await
                .unwrap()
                .unwrap()
                .version,
            2
        );
        assert_eq!(
            media_asset::Entity::find()
                .all(&db)
                .await
                .unwrap()
                .as_slice(),
            std::slice::from_ref(&original)
        );
        assert_eq!(
            std::fs::read(root.as_ref().join(original.storage_key)).unwrap(),
            valid_mp4()
        );
        assert_eq!(count_files(root.as_ref()), 1);
    }
}

/// 重启时根据持久凭证、预备/隔离状态和真实数据库结果恢复视频。
#[tokio::test]
async fn capacity_recovery_handles_prepared_and_isolated_video_slots() {
    let db = database().await;
    let root = TempRoot::new();
    let storage = LocalMediaStorage::initialize(root.as_ref()).await.unwrap();
    for (registered, isolated) in [(true, false), (true, true), (false, false), (false, true)] {
        let asset = store_new_asset(
            &db,
            &storage,
            MediaKind::Video,
            "v.mp4",
            "video/mp4",
            &policy(4096),
            Chunks::bytes(valid_mp4()).0,
        )
        .await
        .unwrap();
        let (formal, marker, hold) =
            prepare_video_proof(root.as_ref(), asset.id, &asset.storage_key);
        if isolated {
            std::fs::rename(&formal, &hold).unwrap();
        }
        if !registered {
            media_asset::Entity::delete_by_id(asset.id)
                .exec(&db)
                .await
                .unwrap();
        }
        movie_harbor_api::media::upload::recover_stale_uploads(
            &db,
            &storage,
            Duration::from_secs(3600),
        )
        .await
        .unwrap();
        assert!(!hold.exists() && !marker.exists());
        assert_eq!(formal.exists(), registered);
        if registered {
            assert_eq!(std::fs::read(formal).unwrap(), valid_mp4());
        }
    }
}

/// 写入与正式视频身份匹配的二版凭证，并在隔离目录预留同 inode 的位置。
fn prepare_video_proof(root: &Path, id: Uuid, key: &str) -> (PathBuf, PathBuf, PathBuf) {
    let formal = root.join(key);
    let marker = write_pending_marker(root, id, key, &formal);
    let mut proof: Value = serde_json::from_slice(&std::fs::read(&marker).unwrap()).unwrap();
    proof["version"] = 2.into();
    std::fs::write(&marker, proof.to_string()).unwrap();
    let hold = root
        .join(".quarantine")
        .join(format!("{}.hold", id.simple()));
    std::fs::hard_link(&marker, &hold).unwrap();
    (formal, marker, hold)
}

/// 为启动测试提交电影视频，使数据库引用和正式文件来自一次真实替换事务。
async fn attach_recovery_fixture(
    db: &DatabaseConnection,
    storage: &LocalMediaStorage,
    id: Uuid,
    version: i64,
) -> Result<media_asset::Model, MediaError> {
    replace_attachment(
        db,
        storage,
        AttachmentTarget::MovieVideo { id, version },
        "v.mp4",
        "video/mp4",
        &policy(4096),
        Chunks::bytes(valid_mp4()).0,
    )
    .await
}

/// 未知格式的凭证不能作为清理依据，文件及两侧凭证必须保留。
#[tokio::test]
async fn recovery_retains_noncanonical_video_proof() {
    let db = database().await;
    let root = TempRoot::new();
    let storage = LocalMediaStorage::initialize(root.as_ref()).await.unwrap();
    let movie = draft_movie(&db, None).await;
    let asset = attach_recovery_fixture(&db, &storage, movie.id, 1)
        .await
        .unwrap();
    let (formal, marker, hold) = prepare_video_proof(root.as_ref(), asset.id, &asset.storage_key);
    let mut proof: Value = serde_json::from_slice(&std::fs::read(&marker).unwrap()).unwrap();
    proof["storage_key"] = asset.storage_key.replacen('/', "//", 1).into();
    std::fs::write(&marker, proof.to_string()).unwrap();
    make_stale(&marker);
    movie_harbor_api::media::upload::recover_stale_uploads(
        &db,
        &storage,
        Duration::from_secs(3600),
    )
    .await
    .unwrap();
    assert!(marker.exists() && hold.exists());
    assert_eq!(std::fs::read(formal).unwrap(), valid_mp4());
}

/// 旧操作暂存了已登记视频时，启动应先恢复正式位置，再处理同一文件的新凭证。
#[tokio::test]
async fn startup_restores_staged_video_before_resolving_its_proof() {
    use movie_harbor_api::media::removal::{self, OwnedMedia};
    let db = database().await;
    let root = TempRoot::new();
    let storage = LocalMediaStorage::initialize(root.as_ref()).await.unwrap();
    let movie = draft_movie(&db, None).await;
    let asset = attach_recovery_fixture(&db, &storage, movie.id, 1)
        .await
        .unwrap();
    let (formal, marker, hold) = prepare_video_proof(root.as_ref(), asset.id, &asset.storage_key);
    make_stale(&marker);
    let staged = removal::stage(
        &storage,
        "replace-media",
        &[OwnedMedia {
            asset_id: asset.id,
            storage_key: asset.storage_key,
        }],
    )
    .await
    .unwrap();
    drop(staged);
    assert!(!formal.exists());
    let _app = app::build(db.clone(), &config(root.as_ref()))
        .await
        .unwrap();
    assert_eq!(std::fs::read(formal).unwrap(), valid_mp4());
    assert!(!marker.exists() && !hold.exists());
    assert_eq!(count_files(root.as_ref()), 1);
}

/// 只在隔离文件已恢复至正式位置后，注入选定目录的持久化失败。
struct FailRestoredDirectory {
    hold: PathBuf,
    directory: String,
}

impl StorageHooks for FailRestoredDirectory {
    /// 正式名已经恢复时使选定目录同步失败，后续重试仍能观察到相同故障。
    fn on_event(&self, event: &StorageEvent) -> std::io::Result<()> {
        if !self.hold.exists()
            && matches!(event, StorageEvent::BeforeDirectorySync(label) if *label == self.directory)
        {
            return Err(std::io::Error::other("directory sync failed"));
        }
        Ok(())
    }
}

/// 还原后的任一目录同步失败，重启重试仍要同步两侧并保留依据直至成功。
#[tokio::test]
async fn restored_video_requires_both_directory_syncs_on_retry() {
    let db = database().await;
    for fail_leaf in [true, false] {
        let root = TempRoot::new();
        let storage = LocalMediaStorage::initialize(root.as_ref()).await.unwrap();
        let movie = draft_movie(&db, None).await;
        let asset = attach_recovery_fixture(&db, &storage, movie.id, 1)
            .await
            .unwrap();
        let (formal, marker, hold) =
            prepare_video_proof(root.as_ref(), asset.id, &asset.storage_key);
        make_stale(&marker);
        std::fs::rename(&formal, &hold).unwrap();
        let directory = if fail_leaf {
            asset.storage_key.rsplit_once('/').unwrap().0
        } else {
            ".quarantine"
        };
        let faulty = LocalMediaStorage::initialize_with_hooks(
            root.as_ref(),
            Arc::new(FailRestoredDirectory {
                hold: hold.clone(),
                directory: directory.into(),
            }),
        )
        .await
        .unwrap();
        for _ in 0..2 {
            assert!(
                movie_harbor_api::media::upload::recover_stale_uploads(
                    &db,
                    &faulty,
                    Duration::from_secs(3600)
                )
                .await
                .is_err()
            );
            assert!(formal.exists() && marker.exists() && !hold.exists());
        }
        movie_harbor_api::media::upload::recover_stale_uploads(
            &db,
            &storage,
            Duration::from_secs(3600),
        )
        .await
        .unwrap();
        assert!(!marker.exists());
        assert_eq!(std::fs::read(formal).unwrap(), valid_mp4());
    }
}

/// 在真实提交已生效后模拟连接丢失确认。
struct LostCommitAcknowledgement;
impl StorageHooks for LostCommitAcknowledgement {
    /// 仅让事务确认失败，后续使用独立启动实例按数据库引用恢复。
    fn on_event(&self, event: &StorageEvent) -> std::io::Result<()> {
        if matches!(event, StorageEvent::ReplacementCommitAcknowledgement) {
            return Err(std::io::Error::other("commit acknowledgement lost"));
        }
        Ok(())
    }
}

/// 提交已生效但响应未知时，恢复保留新视频并收拢旧操作清单。
#[tokio::test]
async fn startup_preserves_committed_video_after_lost_acknowledgement() {
    let db = database().await;
    let root = TempRoot::new();
    let storage = LocalMediaStorage::initialize(root.as_ref()).await.unwrap();
    let movie = draft_movie(&db, None).await;
    let old = attach_recovery_fixture(&db, &storage, movie.id, 1)
        .await
        .unwrap();
    let faulty = LocalMediaStorage::initialize_with_hooks(
        root.as_ref(),
        Arc::new(LostCommitAcknowledgement),
    )
    .await
    .unwrap();
    let error = attach_recovery_fixture(&db, &faulty, movie.id, 2)
        .await
        .unwrap_err();
    assert_eq!(error.to_string(), "media replacement result unknown");
    assert_eq!(count_files(&root.as_ref().join(".incoming")), 1);
    assert_eq!(count_files(&root.as_ref().join(".quarantine")), 1);
    assert!(count_files(&root.as_ref().join(".operations")) >= 2);
    let _app = app::build(db.clone(), &config(root.as_ref()))
        .await
        .unwrap();
    let updated = movie::Entity::find_by_id(movie.id)
        .one(&db)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(updated.version, 3);
    assert_ne!(updated.video_asset_id, Some(old.id));
    let asset = media_asset::Entity::find_by_id(updated.video_asset_id.unwrap())
        .one(&db)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        std::fs::read(root.as_ref().join(asset.storage_key)).unwrap(),
        valid_mp4()
    );
    assert_eq!(count_files(root.as_ref()), 1);
}

/// 旧删除清单与二版凭证并存时，两次独立启动都必须等还原两侧目录同步成功再清清单。
#[tokio::test]
async fn restart_retries_both_directories_before_retiring_removal_manifest() {
    use movie_harbor_api::media::removal::{self, OwnedMedia};
    for fail_shard in [true, false] {
        let db = database().await;
        let root = TempRoot::new();
        let storage = LocalMediaStorage::initialize(root.as_ref()).await.unwrap();
        let movie = draft_movie(&db, None).await;
        let asset = attach_recovery_fixture(&db, &storage, movie.id, 1)
            .await
            .unwrap();
        let (formal, marker, hold) =
            prepare_video_proof(root.as_ref(), asset.id, &asset.storage_key);
        drop(
            removal::stage(
                &storage,
                "replace-media",
                &[OwnedMedia {
                    asset_id: asset.id,
                    storage_key: asset.storage_key.clone(),
                }],
            )
            .await
            .unwrap(),
        );
        let operation = std::fs::read_dir(root.as_ref().join(".operations"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let staged = operation.join("00000000.data");
        let directory = if fail_shard {
            asset.storage_key.rsplit_once('/').unwrap().0.to_owned()
        } else {
            operation
                .strip_prefix(root.as_ref())
                .unwrap()
                .to_str()
                .unwrap()
                .into()
        };
        for _ in 0..2 {
            let restarted = LocalMediaStorage::initialize_with_hooks(
                root.as_ref(),
                Arc::new(FailRestoredDirectory {
                    hold: staged.clone(),
                    directory: directory.clone(),
                }),
            )
            .await
            .unwrap();
            assert!(removal::recover(&db, &restarted).await.is_err());
            assert!(formal.is_file() && !staged.exists() && marker.exists() && hold.exists());
            assert!(operation.join("manifest.json").is_file());
        }
        let _app = app::build(db.clone(), &config(root.as_ref()))
            .await
            .unwrap();
        assert_eq!(count_files(root.as_ref()), 1);
        assert_eq!(std::fs::read(formal).unwrap(), valid_mp4());
    }
}

/// 模拟前一个 API 已退出，PostgreSQL 仍持有修改资产登记或槽位的旧事务。
#[tokio::test]
async fn restart_waits_for_unresolved_media_transaction_before_file_decision() {
    assert_final_files_after_pending_transaction(false).await;
}

/// 首次升级遇到没有 advisory 锁的旧版写事务，也须等它提交或回滚后才能恢复。
#[tokio::test]
async fn upgrade_waits_for_unresolved_legacy_media_writes() {
    assert_final_files_after_pending_transaction(true).await;
}

/// 根据旧版或新版协议建立真实未决写入，分别从上传凭证与删除清单验证最终文件。
async fn assert_final_files_after_pending_transaction(legacy: bool) {
    use movie_harbor_api::media::{
        removal::{self, OwnedMedia},
        upload::recover_stale_uploads,
    };
    use sea_orm::TransactionTrait;
    for deletion in [false, true] {
        for commit in [true, false] {
            let db = database().await;
            let root = TempRoot::new();
            let storage = LocalMediaStorage::initialize(root.as_ref()).await.unwrap();
            let movie = draft_movie(&db, None).await;
            let asset = attach_recovery_fixture(&db, &storage, movie.id, 1)
                .await
                .unwrap();
            let formal = root.as_ref().join(&asset.storage_key);
            if deletion {
                drop(
                    removal::stage(
                        &storage,
                        "delete-movie",
                        &[OwnedMedia {
                            asset_id: asset.id,
                            storage_key: asset.storage_key.clone(),
                        }],
                    )
                    .await
                    .unwrap(),
                );
            } else {
                movie::Entity::delete_by_id(movie.id)
                    .exec(&db)
                    .await
                    .unwrap();
                media_asset::Entity::delete_by_id(asset.id)
                    .exec(&db)
                    .await
                    .unwrap();
                prepare_video_proof(root.as_ref(), asset.id, &asset.storage_key);
            }
            let old = db.begin().await.unwrap();
            // 旧版本仅通过写语句持有关系锁，新版本还在修改资产前持有 advisory 锁。
            if !legacy {
                old.execute_unprepared(
                    "SELECT pg_advisory_xact_lock(1296584018, 'media_asset'::regclass::int)",
                )
                .await
                .unwrap();
            }
            if deletion {
                movie::Entity::delete_by_id(movie.id)
                    .exec(&old)
                    .await
                    .unwrap();
                media_asset::Entity::delete_by_id(asset.id)
                    .exec(&old)
                    .await
                    .unwrap();
            } else {
                asset
                    .clone()
                    .into_active_model()
                    .insert(&old)
                    .await
                    .unwrap();
            }
            let reopened = LocalMediaStorage::initialize(root.as_ref()).await.unwrap();
            let recovery_db = db.clone();
            let recovery = tokio::spawn(async move {
                if deletion {
                    removal::recover(&recovery_db, &reopened).await
                } else {
                    recover_stale_uploads(&recovery_db, &reopened, Duration::from_secs(3600)).await
                }
            });
            // 查看实际的 PostgreSQL 阻塞锁；在旧事务内观测，避免通过时间差推断正确性。
            tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    assert!(!recovery.is_finished(), "旧事务未决时恢复提前完成");
                    let query = if legacy {
                        "SELECT EXISTS (SELECT FROM pg_locks WHERE locktype='relation' AND NOT granted AND mode='ShareLock' AND relation='media_asset'::regclass AND pg_backend_pid()=ANY(pg_blocking_pids(pid))) AS waiting"
                    } else {
                        "SELECT EXISTS (SELECT FROM pg_locks WHERE locktype='advisory' AND NOT granted AND classid=1296584018 AND objid='media_asset'::regclass::oid AND objsubid=2) AS waiting"
                    };
                    let waiting = old.query_one(Statement::from_string(DatabaseBackend::Postgres, query))
                        .await.unwrap().unwrap().try_get::<bool>("", "waiting").unwrap();
                    if waiting { break }
                    tokio::task::yield_now().await;
                }
            }).await.unwrap();
            if commit {
                old.commit().await.unwrap()
            } else {
                old.rollback().await.unwrap()
            }
            recovery.await.unwrap().unwrap();
            let registered = commit != deletion;
            assert_eq!(formal.exists(), registered);
            assert_eq!(count_files(root.as_ref()), usize::from(registered));
        }
    }
}

/// 由 PostgreSQL 写触发器确认登记、替换和删除在实际写连接上均已取得约定的事务锁。
#[tokio::test]
async fn media_writes_hold_recovery_lock_on_their_database_transaction() {
    let db = database().await;
    let root = TempRoot::new();
    let storage = LocalMediaStorage::initialize(root.as_ref()).await.unwrap();
    db.execute_unprepared("CREATE FUNCTION require_media_transaction_lock() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN
        IF NOT EXISTS (SELECT FROM pg_locks WHERE locktype='advisory' AND granted AND pid=pg_backend_pid()
            AND classid=1296584018 AND objid='media_asset'::regclass::oid AND objsubid=2)
        THEN RAISE EXCEPTION 'missing media transaction lock'; END IF;
        IF TG_OP='DELETE' THEN RETURN OLD; ELSE RETURN NEW; END IF; END $$;
        CREATE TRIGGER require_media_transaction_lock BEFORE INSERT OR DELETE ON media_asset
        FOR EACH ROW EXECUTE FUNCTION require_media_transaction_lock()").await.unwrap();
    let poster = store_new_asset(
        &db,
        &storage,
        MediaKind::Poster,
        "poster.png",
        "image/png",
        &policy(4096),
        Chunks::new([PNG]).0,
    )
    .await
    .unwrap();
    let movie = draft_movie(&db, Some(poster.id)).await;
    attach_recovery_fixture(&db, &storage, movie.id, 1)
        .await
        .unwrap();
    movie_harbor_api::movies::service::delete(&db, &storage, movie.id, 2)
        .await
        .unwrap();
    assert_eq!(count_files(root.as_ref()), 0);
}

/// 在被取消的上传执行正式文件回滚时暂停，仅测试线程能够解除暂停。
struct PauseCancelledUploadCleanup {
    entered: tokio::sync::Notify,
    release: Mutex<std::sync::mpsc::Receiver<()>>,
}

impl StorageHooks for PauseCancelledUploadCleanup {
    /// 通知测试回滚已进入删除阶段，并等待它对下一次上传进行一次真实轮询。
    fn on_event(&self, event: &StorageEvent) -> std::io::Result<()> {
        if matches!(event, StorageEvent::BeforeUnlink(_)) {
            self.entered.notify_one();
            self.release
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(5))
                .map_err(std::io::Error::other)?;
        }
        Ok(())
    }
}

/// 等待数据库锁期间取消替换时，析构完成前下一次上传必须仍在等待文件锁。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancelled_replacement_retains_mutex_through_pending_file_cleanup() {
    use sea_orm::TransactionTrait;
    let db = database().await;
    let root = TempRoot::new();
    let (release, receiver) = std::sync::mpsc::channel();
    let hooks = Arc::new(PauseCancelledUploadCleanup {
        entered: tokio::sync::Notify::new(),
        release: Mutex::new(receiver),
    });
    let capacity = Arc::new(UploadCapacityProbe {
        available: 20 << 30,
        promoted: AtomicBool::new(false),
        reads: AtomicUsize::new(0),
    });
    let storage = LocalMediaStorage::initialize_with_hooks_and_capacity_reader(
        root.as_ref(),
        hooks.clone(),
        capacity.clone(),
    )
    .await
    .unwrap();
    let movie = draft_movie(&db, None).await;
    let old = db.begin().await.unwrap();
    old.execute_unprepared(
        "SELECT pg_advisory_xact_lock(1296584018, 'media_asset'::regclass::int)",
    )
    .await
    .unwrap();
    let first_db = db.clone();
    let first_storage = storage.clone();
    let first = tokio::spawn(async move {
        attach_recovery_fixture(&first_db, &first_storage, movie.id, 1).await
    });
    // 先观察首个请求已完成提升并在 PostgreSQL 等待，再取消它，保证命中锁交接窗口。
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let waiting = old.query_one(Statement::from_string(DatabaseBackend::Postgres,
                "SELECT EXISTS (SELECT FROM pg_locks WHERE locktype='advisory' AND NOT granted AND classid=1296584018 AND objid='media_asset'::regclass::oid AND objsubid=2 AND pg_backend_pid()=ANY(pg_blocking_pids(pid))) AS waiting"
            )).await.unwrap().unwrap().try_get::<bool>("", "waiting").unwrap();
            if waiting {break}
            tokio::task::yield_now().await;
        }
    }).await.unwrap();
    first.abort();
    tokio::time::timeout(Duration::from_secs(5), hooks.entered.notified())
        .await
        .unwrap();
    let mut second = std::pin::pin!(attach_recovery_fixture(&db, &storage, movie.id, 1));
    // 单次主动轮询足以区分等待本地锁与已采样，测试结果不依赖任务调度速度。
    let pending = futures_util::poll!(second.as_mut()).is_pending();
    let reads_during_cleanup = capacity.reads.load(Ordering::SeqCst);
    release.send(()).unwrap();
    assert!(first.await.unwrap_err().is_cancelled());
    assert!(pending);
    assert_eq!(reads_during_cleanup, 1, "清理完成前第二个上传已经采样");
    assert_eq!(count_files(root.as_ref()), 0);
    old.rollback().await.unwrap();
    second.await.unwrap();
    assert_eq!(capacity.reads.load(Ordering::SeqCst), 2);
    assert_eq!(count_files(root.as_ref()), 1);
}

/// 兄弟单集先提交后，两种单集写入都须在任何文件或记录变化前拒绝陈旧父版本。
#[tokio::test]
async fn episode_series_precondition_rejects_interleaved_sibling_before_writes() {
    let db = database().await;
    let root = TempRoot::new();
    let app = app::build(db.clone(), &config(root.as_ref()))
        .await
        .unwrap();
    let (cookie, csrf) = credentials(&app).await;
    let (parent, season_id, first, sibling) = (
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
    );
    db.execute_unprepared(&format!(
        "INSERT INTO series (id,name,status,version) VALUES ('{parent}','兄弟单集','draft',1);
         INSERT INTO season (id,series_id,number) VALUES ('{season_id}','{parent}',1);
         INSERT INTO episode (id,season_id,number,name,status,version) VALUES
         ('{first}','{season_id}',1,'第一集','draft',1),('{sibling}','{season_id}',2,'第二集','draft',1)"
    )).await.unwrap();
    let episode_path = format!("/api/admin/series/{parent}/seasons/{season_id}/episodes");
    let target = format!("{episode_path}/{first}");
    let video = format!("/api/admin/media/episodes/{first}/video");
    let file_request = |query: &str| {
        multipart_request(
            format!("{video}?{query}"),
            Some(&cookie),
            Some(&csrf),
            "https://harbor.test",
        )
    };
    // 通过真实的另一个单集写入推进父版本，保持目标版本和文件引用独立不变。
    let sibling_path = format!("{episode_path}/{sibling}");
    let edit_sibling = |version| {
        json_request(
            &app,
            "PATCH",
            &sibling_path,
            json!({"version":version,"name":"兄弟变更"}),
            Some(&cookie),
            Some(&csrf),
            Some("https://harbor.test"),
        )
    };
    let mut target_version = 1;
    for sibling_version in 1..=2 {
        let before = episode::Entity::find_by_id(first)
            .one(&db)
            .await
            .unwrap()
            .unwrap();
        let old_asset = if let Some(id) = before.video_asset_id {
            media_asset::Entity::find_by_id(id).one(&db).await.unwrap()
        } else {
            None
        };
        let previous_parent = series::Entity::find_by_id(parent)
            .one(&db)
            .await
            .unwrap()
            .unwrap()
            .version;
        assert_eq!(edit_sibling(sibling_version).await.status(), StatusCode::OK);
        let consumed = Arc::new(AtomicBool::new(false));
        let observed = consumed.clone();
        let request = file_request(&format!(
            "version={target_version}&series_version={previous_parent}"
        ))
        .map(|body| {
            Body::new(body.map_frame(move |frame| {
                observed.store(true, Ordering::SeqCst);
                frame
            }))
        });
        assert_eq!(
            app.clone().oneshot(request).await.unwrap().status(),
            StatusCode::CONFLICT
        );
        assert!(!consumed.load(Ordering::SeqCst));
        let lifecycle = json_request(
            &app,
            "POST",
            &format!("{target}/publish"),
            json!({"version":target_version,"series_version":previous_parent}),
            Some(&cookie),
            Some(&csrf),
            Some("https://harbor.test"),
        )
        .await;
        assert_eq!(lifecycle.status(), StatusCode::CONFLICT);
        assert_eq!(
            episode::Entity::find_by_id(first)
                .one(&db)
                .await
                .unwrap()
                .unwrap(),
            before
        );
        assert_eq!(
            series::Entity::find_by_id(parent)
                .one(&db)
                .await
                .unwrap()
                .unwrap()
                .version,
            previous_parent + 1
        );
        assert_eq!(
            media_asset::Entity::find().all(&db).await.unwrap(),
            old_asset.clone().into_iter().collect::<Vec<_>>()
        );
        assert_eq!(count_files(root.as_ref()), old_asset.is_some() as usize);
        if let Some(asset) = old_asset {
            assert_eq!(
                std::fs::read(root.as_ref().join(asset.storage_key)).unwrap(),
                valid_mp4()
            );
        }

        let current_parent = previous_parent + 1;
        let uploaded = app
            .clone()
            .oneshot(file_request(&format!(
                "version={target_version}&series_version={current_parent}"
            )))
            .await
            .unwrap();
        assert_eq!(uploaded.status(), StatusCode::OK);
        let body: Value =
            serde_json::from_slice(&uploaded.into_body().collect().await.unwrap().to_bytes())
                .unwrap();
        target_version += 1;
        assert_eq!(body["version"], target_version);
        assert_eq!(body["series_version"], current_parent + 1);
    }
    // 正确父版本可发布，省略该字段的旧调用者仍可按单集版本归档。
    let published = json_request(
        &app,
        "POST",
        &format!("{target}/publish"),
        json!({"version":3,"series_version":5}),
        Some(&cookie),
        Some(&csrf),
        Some("https://harbor.test"),
    )
    .await;
    assert_eq!(published.status(), StatusCode::OK);
    let body: Value =
        serde_json::from_slice(&published.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(body["series_version"], 6);
    let archived = json_request(
        &app,
        "POST",
        &format!("{target}/archive"),
        json!({"version":4}),
        Some(&cookie),
        Some(&csrf),
        Some("https://harbor.test"),
    )
    .await;
    assert_eq!(archived.status(), StatusCode::OK);
}

/// 交付大视频的前一块并暂停下一块，在真实 HTTP 正文边界建立并发屏障。
async fn pause_episode_replacement(
    app: &Router,
    path: String,
    cookie: &str,
    csrf: &str,
) -> (
    tokio::sync::oneshot::Sender<()>,
    tokio::task::JoinHandle<Response>,
) {
    use futures_util::StreamExt;
    let mut video = valid_mp4();
    video.extend(atom(b"free", &vec![0; 1024 * 1024]));
    let request = multipart_file_request(
        path,
        Some(cookie),
        Some(csrf),
        "https://harbor.test",
        "large.mp4",
        "video/mp4",
        video,
    );
    let (parts, body) = request.into_parts();
    let mut bytes = body.collect().await.unwrap().to_bytes();
    let first = bytes.split_to(128 * 1024);
    let (reached, pause) = tokio::sync::oneshot::channel();
    let (resume, wait) = tokio::sync::oneshot::channel();
    let frames = futures_util::stream::iter([Ok::<_, std::io::Error>(first)]).chain(
        futures_util::stream::once(async move {
            reached.send(()).unwrap();
            wait.await.map_err(std::io::Error::other)?;
            Ok(bytes)
        }),
    );
    let request = Request::from_parts(parts, Body::from_stream(frames));
    let router = app.clone();
    let upload = tokio::spawn(async move { router.oneshot(request).await.unwrap() });
    tokio::time::timeout(Duration::from_secs(5), pause)
        .await
        .expect("未读取视频首块")
        .unwrap();
    (resume, upload)
}

/// 传输过程中 MCP 创建可正常提交，兄弟更新会使上传最终 409，且不会登记资产、改变原槽或遗留文件。
#[tokio::test]
async fn guarded_episode_replacement_releases_database_locks_and_rechecks_after_body() {
    const KEY: &str = "episode-upload-concurrency-test";
    let db = database().await;
    let root = TempRoot::new();
    let mut cfg = config(root.as_ref());
    cfg.mcp_api_key_digest = Some(movie_harbor_api::auth::csrf::digest(KEY));
    cfg.max_upload_bytes = 2 * 1024 * 1024;
    let hooks = Arc::new(RecordingHooks::default());
    let storage = LocalMediaStorage::initialize_with_hooks(root.as_ref(), hooks.clone())
        .await
        .unwrap();
    let app = media_test_router(&db, &cfg, storage.clone()).await;
    let (cookie, csrf) = credentials(&app).await;
    let (parent, season, target, sibling, genre) = (
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
    );
    db.execute_unprepared(&format!(
        "INSERT INTO genre (id,name) VALUES ('{genre}','并发题材');
         INSERT INTO series (id,name,version) VALUES ('{parent}','目标剧',1);
         INSERT INTO season (id,series_id,number) VALUES ('{season}','{parent}',1);
         INSERT INTO episode (id,season_id,number,name) VALUES
           ('{target}','{season}',1,'原视频'),('{sibling}','{season}',2,'兄弟集')"
    ))
    .await
    .unwrap();
    let base = format!("/api/admin/media/episodes/{target}/video");
    let original = multipart_request(
        format!("{base}?version=1"),
        Some(&cookie),
        Some(&csrf),
        "https://harbor.test",
    );
    assert_eq!(
        app.clone().oneshot(original).await.unwrap().status(),
        StatusCode::OK
    );
    let before = episode::Entity::find_by_id(target)
        .one(&db)
        .await
        .unwrap()
        .unwrap();
    let old_video = media_asset::Entity::find_by_id(before.video_asset_id.unwrap())
        .one(&db)
        .await
        .unwrap()
        .unwrap();
    // 先通过真实路由暂存可消费海报，确保并发创建会走数据库媒体锁及原子消费事务。
    let mut poster = multipart_file_request(
        "/api/admin/media/posters/stage".into(),
        None,
        None,
        "https://harbor.test",
        "poster.png",
        "image/png",
        PNG.to_vec(),
    );
    poster
        .headers_mut()
        .insert("authorization", format!("Bearer {KEY}").parse().unwrap());
    let staged = app.clone().oneshot(poster).await.unwrap();
    assert_eq!(staged.status(), StatusCode::CREATED);
    let staged: Value =
        serde_json::from_slice(&staged.into_body().collect().await.unwrap().to_bytes()).unwrap();
    let create = Request::builder()
        .method("POST")
        .uri("/api/admin/movies")
        .header("host", "harbor.test")
        .header("authorization", format!("Bearer {KEY}"))
        .header("content-type", "application/json")
        .body(Body::from(
            json!({"name":"并发电影","is_private":true,"year":2024,"synopsis":"简介",
            "duration_seconds":60,"genre_ids":[genre],"staged_poster_token":staged["token"]})
            .to_string(),
        ))
        .unwrap();
    // 序列不随事务回滚，能检出先尝试 INSERT 再发现版本冲突的实现。
    db.execute_unprepared(
        "CREATE SEQUENCE attempted_video_insert;
         CREATE FUNCTION note_video_insert() RETURNS trigger LANGUAGE plpgsql AS $$
           BEGIN PERFORM nextval('attempted_video_insert'); RETURN NEW; END $$;
         CREATE TRIGGER note_video_insert BEFORE INSERT ON media_asset FOR EACH ROW
           WHEN (NEW.purpose='video') EXECUTE FUNCTION note_video_insert()",
    )
    .await
    .unwrap();
    hooks.events.lock().unwrap().clear();
    let (resume, upload) = pause_episode_replacement(
        &app,
        format!("{base}?version=2&series_version=2"),
        &cookie,
        &csrf,
    )
    .await;
    let created = tokio::time::timeout(Duration::from_secs(5), app.clone().oneshot(create)).await;
    if created.is_err() {
        resume.send(()).unwrap();
        let _ = upload.await;
        panic!("单集上传暂停期间，需取得媒体咨询锁的 MCP 电影创建未完成");
    }
    let created = created.unwrap().unwrap();
    assert_eq!(created.status(), StatusCode::CREATED);
    let created: Value =
        serde_json::from_slice(&created.into_body().collect().await.unwrap().to_bytes()).unwrap();
    let movie_id: Uuid = created["id"].as_str().unwrap().parse().unwrap();
    let created_movie = movie::Entity::find_by_id(movie_id)
        .one(&db)
        .await
        .unwrap()
        .unwrap();
    let poster_asset = media_asset::Entity::find_by_id(created_movie.poster_asset_id.unwrap())
        .one(&db)
        .await
        .unwrap()
        .unwrap();
    let edited = tokio::time::timeout(
        Duration::from_secs(5),
        json_request(
            &app,
            "PATCH",
            &format!("/api/admin/series/{parent}/seasons/{season}/episodes/{sibling}"),
            json!({"version":1,"name":"传输期间修改"}),
            Some(&cookie),
            Some(&csrf),
            Some("https://harbor.test"),
        ),
    )
    .await
    .expect("单集上传在传输期间仍持父行锁");
    assert_eq!(edited.status(), StatusCode::OK);
    resume.send(()).unwrap();
    assert_eq!(
        upload.await.unwrap().status(),
        StatusCode::CONFLICT,
        "最终提交须重新核对兄弟更新后的父版本"
    );
    let events = std::mem::take(&mut *hooks.events.lock().unwrap());
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event, StorageEvent::BeforePromote(_)))
            .count(),
        0,
        "父版本冲突时仍进入了正式文件提升"
    );
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, StorageEvent::Promoted(_))
                || matches!(event, StorageEvent::FileSynced(name) if name.ends_with(".pending"))),
        "父版本冲突不能写入凭证或正式文件"
    );
    assert_eq!(
        episode::Entity::find_by_id(target)
            .one(&db)
            .await
            .unwrap()
            .unwrap(),
        before
    );
    assert_eq!(
        series::Entity::find_by_id(parent)
            .one(&db)
            .await
            .unwrap()
            .unwrap()
            .version,
        3
    );
    assert_eq!(media_asset::Entity::find().all(&db).await.unwrap().len(), 2);
    let attempted = db
        .query_one(Statement::from_string(
            DatabaseBackend::Postgres,
            "SELECT is_called FROM attempted_video_insert",
        ))
        .await
        .unwrap()
        .unwrap();
    assert!(
        !attempted.try_get::<bool>("", "is_called").unwrap(),
        "过期的请求先写了媒体资产"
    );
    assert_eq!(
        media_asset::Entity::find_by_id(old_video.id)
            .one(&db)
            .await
            .unwrap()
            .unwrap(),
        old_video
    );
    assert_eq!(
        std::fs::read(root.as_ref().join(old_video.storage_key)).unwrap(),
        valid_mp4()
    );
    assert_eq!(
        std::fs::read(root.as_ref().join(poster_asset.storage_key)).unwrap(),
        PNG
    );
    assert_eq!(count_files(root.as_ref()), 2);

    // 最终事务已通过版本检查但发布凭证时卷满，507 前须移除本次分片及已经发布的凭证。
    hooks.fail_published_marker.store(true, Ordering::SeqCst);
    let full = multipart_request(
        format!("{base}?version=2&series_version=3"),
        Some(&cookie),
        Some(&csrf),
        "https://harbor.test",
    );
    assert_eq!(
        app.clone().oneshot(full).await.unwrap().status(),
        StatusCode::INSUFFICIENT_STORAGE
    );
    assert_eq!(
        count_files(root.as_ref()),
        2,
        "凭证发布时卷满遗留了未登记文件"
    );
    assert_eq!(
        episode::Entity::find_by_id(target)
            .one(&db)
            .await
            .unwrap()
            .unwrap(),
        before
    );
    hooks.events.lock().unwrap().clear();
    // 匹配的新版本允许一次提升；之后模拟另一次替换已提交但确认丢失，启动应按凭证保留新槽位。
    let success = multipart_request(
        format!("{base}?version=2&series_version=3"),
        Some(&cookie),
        Some(&csrf),
        "https://harbor.test",
    );
    assert_eq!(
        app.clone().oneshot(success).await.unwrap().status(),
        StatusCode::OK
    );
    let events = std::mem::take(&mut *hooks.events.lock().unwrap());
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event, StorageEvent::BeforePromote(_)))
            .count(),
        1
    );
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event, StorageEvent::Promoted(_)))
            .count(),
        1
    );
    hooks.lose_acknowledgement.store(true, Ordering::SeqCst);
    let unknown = multipart_request(
        format!("{base}?version=3&series_version=4"),
        Some(&cookie),
        Some(&csrf),
        "https://harbor.test",
    );
    let unknown = app.oneshot(unknown).await.unwrap();
    assert_eq!(unknown.status(), StatusCode::INTERNAL_SERVER_ERROR);
    let unknown: Value =
        serde_json::from_slice(&unknown.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(unknown["code"], "media_replace_outcome_unknown");
    let episode = episode::Entity::find_by_id(target)
        .one(&db)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(episode.version, 4);
    let key = media_asset::Entity::find_by_id(episode.video_asset_id.unwrap())
        .one(&db)
        .await
        .unwrap()
        .unwrap()
        .storage_key;
    assert_eq!(count_files(&root.as_ref().join(".incoming")), 1);
    assert_eq!(count_files(&root.as_ref().join(".quarantine")), 1);
    assert!(count_files(&root.as_ref().join(".operations")) >= 2);
    movie_harbor_api::media::prepare_for_serving(&db, &storage)
        .await
        .unwrap();
    assert_eq!(std::fs::read(root.as_ref().join(key)).unwrap(), valid_mp4());
    assert_eq!(count_files(root.as_ref()), 2);
}

/// 在最终事务真正等待时检查磁盘边界，取消只清除自己的分片，同名替代物不得被提升或删除。
#[tokio::test]
async fn waiting_episode_upload_owns_only_its_validated_part() {
    use sea_orm::TransactionTrait;
    for substitute in [false, true] {
        let db = database().await;
        let root = TempRoot::new();
        let mut cfg = config(root.as_ref());
        cfg.max_upload_bytes = 2 * 1024 * 1024;
        let app = app::build(db.clone(), &cfg).await.unwrap();
        let (cookie, csrf) = credentials(&app).await;
        let (parent, season, episode) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        db.execute_unprepared(&format!(
            "INSERT INTO series(id,name) VALUES ('{parent}','父剧');
             INSERT INTO season(id,series_id,number) VALUES ('{season}','{parent}',1);
             INSERT INTO episode(id,season_id,number,name) VALUES ('{episode}','{season}',1,'单集')"
        ))
        .await
        .unwrap();
        let (resume, upload) = pause_episode_replacement(
            &app,
            format!("/api/admin/media/episodes/{episode}/video?version=1&series_version=1"),
            &cookie,
            &csrf,
        )
        .await;
        let gate = db.begin().await.unwrap();
        gate.execute_unprepared(
            "SELECT pg_advisory_xact_lock(1296584018, 'media_asset'::regclass::int)",
        )
        .await
        .unwrap();
        resume.send(()).unwrap();
        // 等待上传完成正文验证并请求最终咨询锁后，才检查临时区和正式目录。
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let blocked = gate.query_one(Statement::from_string(DatabaseBackend::Postgres,
                    "SELECT EXISTS (SELECT FROM pg_locks WHERE locktype='advisory' AND NOT granted
                     AND pg_backend_pid()=ANY(pg_blocking_pids(pid))) AS waiting"
                )).await.unwrap().unwrap();
                if blocked.try_get::<bool>("", "waiting").unwrap() {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("上传未进入最终事务屏障");
        let parts: Vec<_> = std::fs::read_dir(root.as_ref().join(".incoming"))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        assert_eq!(parts.len(), 1);
        assert_eq!(parts[0].extension().unwrap(), "part");
        assert!(std::fs::metadata(&parts[0]).unwrap().len() > 1024 * 1024);
        assert!(!root.as_ref().join("video").exists());
        assert_eq!(count_files(root.as_ref()), 1);
        if substitute {
            std::fs::remove_file(&parts[0]).unwrap();
            std::fs::write(&parts[0], b"unrelated replacement").unwrap();
            gate.rollback().await.unwrap();
            assert_eq!(
                upload.await.unwrap().status(),
                StatusCode::INTERNAL_SERVER_ERROR
            );
            assert_eq!(
                std::fs::read(&parts[0]).expect("误删同名外来分片"),
                b"unrelated replacement"
            );
        } else {
            upload.abort();
            assert!(upload.await.unwrap_err().is_cancelled());
            gate.rollback().await.unwrap();
            assert_eq!(count_files(root.as_ref()), 0);
        }
        assert!(
            media_asset::Entity::find()
                .all(&db)
                .await
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            episode::Entity::find_by_id(episode)
                .one(&db)
                .await
                .unwrap()
                .unwrap()
                .version,
            1
        );
    }
}

/// 实际复制完整备份到新目录：只在数据库、凭证和正式文件字节全部吻合时结清已提交凭证。
#[tokio::test]
async fn startup_validates_restored_video_with_new_inode_and_keeps_mismatches() {
    for (hold_present, corrupt, wrong_db, registered) in [
        (true, false, false, true),
        (false, false, false, true),
        (true, true, false, true),
        (false, true, false, true),
        (true, false, true, true),
        (true, false, false, false),
    ] {
        let db = database().await;
        let original = TempRoot::new();
        let storage = LocalMediaStorage::initialize(original.as_ref())
            .await
            .unwrap();
        let movie = draft_movie(&db, None).await;
        let asset = attach_recovery_fixture(&db, &storage, movie.id, 1)
            .await
            .unwrap();
        let (formal, marker, _) =
            prepare_video_proof(original.as_ref(), asset.id, &asset.storage_key);
        let backup = TempRoot::new();
        LocalMediaStorage::initialize(backup.as_ref())
            .await
            .unwrap();
        let copied = backup.as_ref().join(&asset.storage_key);
        std::fs::create_dir_all(copied.parent().unwrap()).unwrap();
        std::fs::copy(&formal, &copied).unwrap();
        assert_ne!(
            std::fs::metadata(&formal).unwrap().ino(),
            std::fs::metadata(&copied).unwrap().ino()
        );
        let proof = backup
            .as_ref()
            .join(".incoming")
            .join(marker.file_name().unwrap());
        std::fs::copy(&marker, &proof).unwrap();
        let held = backup
            .as_ref()
            .join(".quarantine")
            .join(format!("{}.hold", asset.id.simple()));
        if hold_present {
            std::fs::hard_link(&proof, &held).unwrap();
        }
        let mut bytes = valid_mp4();
        if corrupt {
            bytes[0] ^= 1;
            std::fs::write(&copied, &bytes).unwrap();
        }
        if wrong_db {
            db.execute_unprepared(&format!(
                "UPDATE media_asset SET checksum_sha256=repeat('a',64) WHERE id='{}'",
                asset.id
            ))
            .await
            .unwrap();
        }
        if !registered {
            db.execute_unprepared(&format!("UPDATE movie SET video_asset_id=NULL WHERE id='{}'; DELETE FROM media_asset WHERE id='{}'",movie.id,asset.id)).await.unwrap();
        }
        let startup = app::build(db.clone(), &config(backup.as_ref())).await;
        let valid = !corrupt && !wrong_db && registered;
        assert_eq!(startup.is_ok(), valid);
        assert_eq!(std::fs::read(&copied).unwrap(), bytes);
        assert_eq!(proof.exists(), !valid);
        assert_eq!(held.exists(), !valid && hold_present);
    }
}

/// 观察私有目录中的真实硬链接，按需在链接已建立后模拟目录无法同步。
struct StartupLinkProbe {
    root: PathBuf,
    observed: AtomicBool,
    fail: bool,
}

impl StorageHooks for StartupLinkProbe {
    /// 收到隔离目录已同步事件时核对两侧的 inode，随后可注入启动错误检查清理。
    fn on_event(&self, event: &StorageEvent) -> std::io::Result<()> {
        if matches!(event, StorageEvent::DirectorySynced(label) if label == ".quarantine") {
            for item in std::fs::read_dir(self.root.join(".quarantine"))? {
                let item = item?;
                let source = self.root.join(".incoming").join(item.file_name());
                if source.exists() && std::fs::metadata(source)?.ino() == item.metadata()?.ino() {
                    self.observed.store(true, Ordering::SeqCst);
                    if self.fail {
                        return Err(std::io::Error::other("injected probe failure"));
                    }
                }
            }
        }
        Ok(())
    }
}

/// 启动成功与失败都只短暂占用真实私有硬链接，失败时必须给出可诊断的前置条件。
#[tokio::test]
async fn startup_probes_hard_links_and_cleans_both_private_directories() {
    let db = database().await;
    for fail in [false, true] {
        let root = TempRoot::new();
        let hooks = Arc::new(StartupLinkProbe {
            root: root.as_ref().into(),
            observed: AtomicBool::new(false),
            fail,
        });
        let storage = LocalMediaStorage::initialize_with_hooks(root.as_ref(), hooks.clone())
            .await
            .unwrap();
        let result = movie_harbor_api::media::prepare_for_serving(&db, &storage).await;
        assert!(
            hooks.observed.load(Ordering::SeqCst),
            "启动时从未建立真实硬链接"
        );
        if fail {
            assert!(result.err().unwrap().to_string().contains("hard-link"));
        } else {
            assert!(result.is_ok());
        }
        assert_eq!(count_files(root.as_ref()), 0);
    }
}

/// 在源探测文件已持久化后占据目标名，模拟真正的 linkat 失败以核对错误与清理范围。
struct ProbeNameCollision(PathBuf);

impl StorageHooks for ProbeNameCollision {
    /// 在探测源事件中创建一个无关的独立文件，模拟同名目标已存在。
    fn on_event(&self, event: &StorageEvent) -> std::io::Result<()> {
        if let StorageEvent::FileSynced(source) = event {
            let name = Path::new(source).file_name().unwrap();
            std::fs::write(self.0.join(".quarantine").join(name), b"existing")?;
        }
        Ok(())
    }
}

/// linkat 自身失败时，进程启动诊断指明硬链接能力，探测源已清理且未删除碰撞文件。
#[tokio::test]
async fn startup_reports_a_real_hard_link_error_without_removing_an_existing_target() {
    let db = database().await;
    let root = TempRoot::new();
    let storage = LocalMediaStorage::initialize_with_hooks(
        root.as_ref(),
        Arc::new(ProbeNameCollision(root.as_ref().into())),
    )
    .await
    .unwrap();
    let error = movie_harbor_api::media::prepare_for_serving(&db, &storage)
        .await
        .expect_err("启动应因目标碰撞失败");
    // Rust 的 main 返回错误使用 Debug 输出，运维日志中也应直接说明所需能力。
    assert!(format!("{error:?}").contains("hard-link"), "{error:?}");
    assert_eq!(count_files(&root.as_ref().join(".incoming")), 0);
    let files = std::fs::read_dir(root.as_ref().join(".quarantine"))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert_eq!(files.len(), 1);
    assert_eq!(std::fs::read(files[0].path()).unwrap(), b"existing");
}

/// 模拟磁盘仍被待回滚视频占满时拒绝新的探测项，恢复清单结清后可重新分配。
struct FullUntilRecovery {
    marker: PathBuf,
    probed: AtomicBool,
}

impl StorageHooks for FullUntilRecovery {
    /// 只有探测项创建时才注入 ENOSPC，已有预留位置仍可用于回滚。
    fn on_event(&self, event: &StorageEvent) -> std::io::Result<()> {
        if matches!(event, StorageEvent::FileSynced(name) if name.contains(".hard-link-probe-")) {
            self.probed.store(true, Ordering::SeqCst);
            if self.marker.exists() {
                return Err(std::io::Error::from(std::io::ErrorKind::StorageFull));
            }
        }
        Ok(())
    }
}

/// 启动时先用预留位置回收未登记视频，已有恢复必须有机会为卷能力探测释放空间。
#[tokio::test]
async fn startup_releases_rollback_space_before_allocating_hard_link_probe() {
    let db = database().await;
    let root = TempRoot::new();
    let storage = LocalMediaStorage::initialize(root.as_ref()).await.unwrap();
    let asset = store_new_asset(
        &db,
        &storage,
        MediaKind::Video,
        "v.mp4",
        "video/mp4",
        &policy(4096),
        Chunks::bytes(valid_mp4()).0,
    )
    .await
    .unwrap();
    let (_, marker, _) = prepare_video_proof(root.as_ref(), asset.id, &asset.storage_key);
    media_asset::Entity::delete_by_id(asset.id)
        .exec(&db)
        .await
        .unwrap();
    let hooks = Arc::new(FullUntilRecovery {
        marker,
        probed: AtomicBool::new(false),
    });
    let reopened = LocalMediaStorage::initialize_with_hooks(root.as_ref(), hooks.clone())
        .await
        .unwrap();
    movie_harbor_api::media::prepare_for_serving(&db, &reopened)
        .await
        .expect("启动探测不得阻塞可释放空间的恢复");
    assert!(hooks.probed.load(Ordering::SeqCst));
    assert_eq!(count_files(root.as_ref()), 0);
}

/// 用带 BOM、混合换行和非提示块的字幕样本验证原始文件完整保存。
const VTT: &[u8] = "\u{feff}WEBVTT 标题\r\n\r\nNOTE a comment\r\nnotes\r\n\r\nSTYLE\r\n::cue { color: lime; }\r\n\r\nREGION\r\nid:demo\r\n\r\ncue-1\r\n00:00.000 --> 00:03.000 region:demo\r\n你好\r\n".as_bytes();

/// 带 BOM、CRLF 和正文逗号的 SSA 样本，用于检验字节保持及时间字段解析。
const SSA: &str = "\u{feff}[Script Info]\r\nScriptType: v4.00\r\n\r\n[V4 Styles]\r\n\r\n[Events]\r\nFormat: Marked, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\r\nDialogue: Marked=0,0:00:00.00,0:00:03.00,Default,,0,0,0,,你好，SSA, world\r\n";

/// 在字幕测试中读取 JSON 并确认路由状态，保留响应正文供排查错误。
async fn subtitle_response(response: Response, expected: StatusCode) -> Value {
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(status, expected, "{}", String::from_utf8_lossy(&bytes));
    serde_json::from_slice(&bytes).unwrap()
}

/// 在字幕及内容删除测试中用后台会话执行真实读写请求。
async fn subtitle_admin_request(
    app: &Router,
    auth: &(String, String),
    method: &str,
    path: &str,
    body: Value,
) -> Response {
    app.clone()
        .oneshot(
            Request::builder()
                .method(method)
                .uri(path)
                .header("host", "harbor.test")
                .header("origin", "https://harbor.test")
                .header("cookie", &auth.0)
                .header("x-csrf-token", &auth.1)
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap()
}

/// 在上传测试中按文件名和声明 MIME 提交字幕表单。
async fn upload_test_subtitle(
    app: &Router,
    auth: &(String, String),
    path: &str,
    name: &str,
    mime: &str,
    bytes: &[u8],
) -> Response {
    app.clone()
        .oneshot(multipart_file_request(
            path.into(),
            Some(&auth.0),
            Some(&auth.1),
            "https://harbor.test",
            name,
            mime,
            bytes.to_vec(),
        ))
        .await
        .unwrap()
}

/// 验证 SSA 复用电影字幕槽，拒绝伪造内容并保存规范 MIME、原名和原始字节。
#[tokio::test]
async fn ssa_movie_upload_validates_content_and_replaces_webvtt_in_the_same_slot() {
    let db = database().await;
    let root = TempRoot::new();
    let movie = draft_movie(&db, None).await;
    let app = app::build(db.clone(), &config(root.as_ref()))
        .await
        .unwrap();
    let auth = credentials(&app).await;
    let path = format!("/api/admin/media/movies/{}/subtitle", movie.id);
    let detail_path = format!("/api/admin/movies/{}", movie.id);

    let first = subtitle_response(
        upload_test_subtitle(
            &app,
            &auth,
            &format!("{path}?version=1"),
            "old.vtt",
            "text/vtt",
            VTT,
        )
        .await,
        StatusCode::OK,
    )
    .await;
    let old_id = Uuid::parse_str(first["id"].as_str().unwrap()).unwrap();
    let old = media_asset::Entity::find_by_id(old_id)
        .one(&db)
        .await
        .unwrap()
        .unwrap();
    let mut invalid_utf8 = SSA.as_bytes().to_vec();
    invalid_utf8.push(0xff);
    let oversized = vec![b'a'; 5 * 1024 * 1024 + 1];
    let ass = SSA
        .replace("v4.00", "v4.00+")
        .replace("Marked,", "Layer,")
        .replace("Marked=0", "0");
    let ass_styles = SSA.replace("[Events]", "[V4+ Styles] ; ASS\r\n[Events]");
    let no_dialogue = SSA.replace("Dialogue:", "Comment:");
    let invalid_time = SSA.replace("0:00:03.00", "0:99:03.00");
    let backwards_time = SSA.replace("0:00:03.00", "0:00:00.00");
    for (name, mime, bytes, status, code) in [
        (
            "renamed-vtt.ssa",
            "text/plain",
            VTT,
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "media_content_mismatch",
        ),
        (
            "renamed-ass.ssa",
            "text/plain",
            ass.as_bytes(),
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "media_content_mismatch",
        ),
        (
            "ass-style.ssa",
            "text/x-ssa",
            ass_styles.as_bytes(),
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "media_content_mismatch",
        ),
        (
            "bad-encoding.ssa",
            "text/x-ssa",
            invalid_utf8.as_slice(),
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "media_content_mismatch",
        ),
        (
            "no-dialogue.ssa",
            "text/x-ssa",
            no_dialogue.as_bytes(),
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "media_content_mismatch",
        ),
        (
            "invalid-time.ssa",
            "text/x-ssa",
            invalid_time.as_bytes(),
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "media_content_mismatch",
        ),
        (
            "backwards-time.ssa",
            "text/x-ssa",
            backwards_time.as_bytes(),
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "media_content_mismatch",
        ),
        (
            "renamed-ssa.ass",
            "text/plain",
            SSA.as_bytes(),
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "media_content_mismatch",
        ),
        (
            "wrong-mime.ssa",
            "text/vtt",
            SSA.as_bytes(),
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "subtitle_format_unsupported",
        ),
        (
            "too-large.ssa",
            "text/x-ssa",
            oversized.as_slice(),
            StatusCode::PAYLOAD_TOO_LARGE,
            "",
        ),
    ] {
        let response =
            upload_test_subtitle(&app, &auth, &format!("{path}?version=2"), name, mime, bytes)
                .await;
        let body = subtitle_response(response, status).await;
        assert_eq!(
            body["code"].as_str().unwrap_or_default(),
            code,
            "{name}: {body}"
        );
    }
    let detail = subtitle_response(
        subtitle_admin_request(&app, &auth, "GET", &detail_path, Value::Null).await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(detail["version"], 2);
    assert_eq!(detail["subtitle"]["id"], first["id"]);
    let old_file = root.as_ref().join(&old.storage_key);
    assert_eq!(tokio::fs::read(&old_file).await.unwrap(), VTT);

    let replaced = subtitle_response(
        upload_test_subtitle(
            &app,
            &auth,
            &format!("{path}?version=2"),
            "字幕.SSA",
            "text/plain; charset=utf-8",
            SSA.as_bytes(),
        )
        .await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(replaced["version"], 3);
    assert_eq!(replaced["mime_type"], "text/x-ssa");
    assert_eq!(replaced["original_name"], "字幕.SSA");
    assert!(!old_file.exists());
    assert!(
        media_asset::Entity::find_by_id(old_id)
            .one(&db)
            .await
            .unwrap()
            .is_none()
    );
    let id = Uuid::parse_str(replaced["id"].as_str().unwrap())
        .unwrap()
        .simple()
        .to_string();
    let key = format!("subtitle/{}/{id}.ssa", &id[..2]);
    let detail = subtitle_response(
        subtitle_admin_request(&app, &auth, "GET", &detail_path, Value::Null).await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(detail["subtitle"]["url"], format!("/media/{key}"));
    assert_eq!(detail["subtitle"]["local_path"], format!("/media/{key}"));
    assert_eq!(
        tokio::fs::read(root.as_ref().join(key)).await.unwrap(),
        SSA.as_bytes()
    );
}

/// 验证 ASS 保存原始文件，拒绝错误版本与时间，替换时同步清理旧文件。
#[tokio::test]
async fn ass_movie_upload_validates_and_replaces_original_bytes() {
    let db = database().await;
    let root = TempRoot::new();
    let movie = draft_movie(&db, None).await;
    let app = app::build(db.clone(), &config(root.as_ref()))
        .await
        .unwrap();
    let auth = credentials(&app).await;
    let path = format!("/api/admin/media/movies/{}/subtitle", movie.id);
    let ass = SSA
        .replace("v4.00", "v4.00+")
        .replace("[V4 Styles]", "[V4+ Styles]")
        .replace("Marked,", "Layer,")
        .replace("Marked=0", "0");
    let added = subtitle_response(
        upload_test_subtitle(
            &app,
            &auth,
            &format!("{path}?version=1"),
            "字幕.ASS",
            "text/x-ass",
            ass.as_bytes(),
        )
        .await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(added["mime_type"], "text/x-ass");
    assert_eq!(added["original_name"], "字幕.ASS");
    let id = Uuid::parse_str(added["id"].as_str().unwrap())
        .unwrap()
        .simple()
        .to_string();
    let previous = root
        .as_ref()
        .join(format!("subtitle/{}/{id}.ass", &id[..2]));
    assert_eq!(tokio::fs::read(&previous).await.unwrap(), ass.as_bytes());

    for invalid in [
        SSA.to_owned(),
        ass.replace("v4.00+", "v4.00++"),
        ass.replace("[V4+ Styles]", "[V4 Styles]"),
        ass.replace("0:00:03.00", "0:00:00.00"),
        ass.replace("Dialogue:", "Comment:"),
    ] {
        let rejected = subtitle_response(
            upload_test_subtitle(
                &app,
                &auth,
                &format!("{path}?version=2"),
                "invalid.ass",
                "text/x-ass",
                invalid.as_bytes(),
            )
            .await,
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
        )
        .await;
        assert_eq!(rejected["code"], "media_content_mismatch");
        assert_eq!(tokio::fs::read(&previous).await.unwrap(), ass.as_bytes());
    }
    let replaced = subtitle_response(
        upload_test_subtitle(
            &app,
            &auth,
            &format!("{path}?version=2"),
            "updated.vtt",
            "text/vtt",
            VTT,
        )
        .await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(replaced["version"], 3);
    assert!(!previous.exists());
}

/// 验证电影字幕替换、无效输入、回滚与删除均遵守版本和同步清理规则。
#[tokio::test]
async fn webvtt_movie_upload_replaces_removes_and_preserves_on_failure() {
    let db = database().await;
    let root = TempRoot::new();
    let movie = draft_movie(&db, None).await;
    let app = app::build(db.clone(), &config(root.as_ref()))
        .await
        .unwrap();
    let auth = credentials(&app).await;
    let path = format!("/api/admin/media/movies/{}/subtitle", movie.id);
    let detail_path = format!("/api/admin/movies/{}", movie.id);

    let initial = subtitle_response(
        upload_test_subtitle(
            &app,
            &auth,
            &format!("{path}?version=1"),
            "字幕.VTT",
            "application/octet-stream",
            VTT,
        )
        .await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(initial["version"], 2);
    assert_eq!(initial["mime_type"], "text/vtt");
    assert_eq!(initial["original_name"], "字幕.VTT");
    let first_id = Uuid::parse_str(initial["id"].as_str().unwrap()).unwrap();
    let key = format!(
        "subtitle/{}/{}.vtt",
        &first_id.simple().to_string()[..2],
        first_id.simple()
    );
    assert_eq!(
        tokio::fs::read(root.as_ref().join(&key)).await.unwrap(),
        VTT
    );
    let detail = subtitle_response(
        subtitle_admin_request(&app, &auth, "GET", &detail_path, Value::Null).await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(detail["subtitle"]["id"], initial["id"]);
    assert_eq!(detail["subtitle"]["local_path"], format!("/media/{key}"));

    let oversized = vec![b'a'; 5 * 1024 * 1024 + 1];
    for (name, bytes, version, expected) in [
        ("bad.srt", VTT, 2, StatusCode::UNSUPPORTED_MEDIA_TYPE),
        (
            "bad.vtt",
            b"WEBVTT\n\n00:00.000 --> 00:03.000\n\xff",
            2,
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
        ),
        (
            "bad.vtt",
            b"WEBVTT\n\n00:02.000 --> 00:01.000\nReversed",
            2,
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
        ),
        (
            "bad.vtt",
            b"WEBVTT\n\nNOTE text\n00:00.000 --> 00:02.000\nNot a cue",
            2,
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
        ),
        (
            "large.vtt",
            oversized.as_slice(),
            2,
            StatusCode::PAYLOAD_TOO_LARGE,
        ),
        ("stale.vtt", VTT, 1, StatusCode::CONFLICT),
    ] {
        let response = upload_test_subtitle(
            &app,
            &auth,
            &format!("{path}?version={version}"),
            name,
            "text/vtt",
            bytes,
        )
        .await;
        assert_eq!(response.status(), expected, "{name}");
    }
    // 触发旧资产记录删除失败，验证事务回滚后同一文件及版本仍可继续替换。
    db.execute_unprepared("CREATE TABLE test_protected_subtitle (asset_id uuid REFERENCES media_asset(id)); INSERT INTO test_protected_subtitle SELECT id FROM media_asset WHERE purpose = 'subtitle'").await.unwrap();
    let failed = upload_test_subtitle(
        &app,
        &auth,
        &format!("{path}?version=2"),
        "rollback.vtt",
        "text/vtt",
        VTT,
    )
    .await;
    assert_eq!(failed.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(
        tokio::fs::read(root.as_ref().join(&key)).await.unwrap(),
        VTT
    );
    let detail = subtitle_response(
        subtitle_admin_request(&app, &auth, "GET", &detail_path, Value::Null).await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(detail["version"], 2);
    assert_eq!(detail["subtitle"]["id"], initial["id"]);
    db.execute_unprepared("DROP TABLE test_protected_subtitle")
        .await
        .unwrap();

    let replaced = subtitle_response(
        upload_test_subtitle(
            &app,
            &auth,
            &format!("{path}?version=2"),
            "new.vtt",
            "text/vtt",
            b"WEBVTT\r\r00:00.000 --> 00:03.000\rNew",
        )
        .await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(replaced["version"], 3);
    assert!(!root.as_ref().join(key).exists());
    assert!(
        media_asset::Entity::find_by_id(first_id)
            .one(&db)
            .await
            .unwrap()
            .is_none()
    );
    let replaced_id = Uuid::parse_str(replaced["id"].as_str().unwrap()).unwrap();
    let replaced_asset = media_asset::Entity::find_by_id(replaced_id)
        .one(&db)
        .await
        .unwrap()
        .unwrap();

    let removed = subtitle_response(
        subtitle_admin_request(
            &app,
            &auth,
            "DELETE",
            &format!("{path}?version=3"),
            Value::Null,
        )
        .await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(removed, json!({"version": 4}));
    assert!(!root.as_ref().join(replaced_asset.storage_key).exists());
    assert!(
        media_asset::Entity::find_by_id(replaced_id)
            .one(&db)
            .await
            .unwrap()
            .is_none()
    );
    let detail = subtitle_response(
        subtitle_admin_request(&app, &auth, "GET", &detail_path, Value::Null).await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(detail["subtitle"], Value::Null);

    for status in ["published", "archived"] {
        db.execute_unprepared(&format!("UPDATE movie SET status = '{status}'"))
            .await
            .unwrap();
        let response = upload_test_subtitle(
            &app,
            &auth,
            &format!("{path}?version=4"),
            "draft-only.vtt",
            "text/vtt",
            VTT,
        )
        .await;
        assert_eq!(response.status(), StatusCode::CONFLICT);
        let response = subtitle_admin_request(
            &app,
            &auth,
            "DELETE",
            &format!("{path}?version=4"),
            Value::Null,
        )
        .await;
        assert_eq!(response.status(), StatusCode::CONFLICT);
    }

    // 重新绑定字幕，再替换视频，确认两个槽位可独立更新且永久删除计入两类文件。
    db.execute_unprepared("UPDATE movie SET status = 'draft'")
        .await
        .unwrap();
    let mut exact_limit = b"WEBVTT\n\nNOTE ".to_vec();
    let cue = b"\n\n00:00.000 --> 00:03.000\nAt the limit\n";
    exact_limit.resize(5 * 1024 * 1024 - cue.len(), b'a');
    exact_limit.extend_from_slice(cue);
    let subtitle = subtitle_response(
        upload_test_subtitle(
            &app,
            &auth,
            &format!("{path}?version=4"),
            "at-limit.vtt",
            "text/plain; charset=utf-8",
            &exact_limit,
        )
        .await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(subtitle["byte_size"], 5 * 1024 * 1024);
    assert_eq!(subtitle["mime_type"], "text/vtt");
    let mut video_ids = Vec::new();
    for version in [5, 6] {
        let video_path = format!(
            "/api/admin/media/movies/{}/video?version={version}",
            movie.id
        );
        let video = app
            .clone()
            .oneshot(multipart_request(
                video_path,
                Some(&auth.0),
                Some(&auth.1),
                "https://harbor.test",
            ))
            .await
            .unwrap();
        let video = subtitle_response(video, StatusCode::OK).await;
        assert_eq!(video["version"], version + 1);
        video_ids.push(Uuid::parse_str(video["id"].as_str().unwrap()).unwrap());
    }
    assert_ne!(video_ids[0], video_ids[1]);
    assert!(
        media_asset::Entity::find_by_id(video_ids[0])
            .one(&db)
            .await
            .unwrap()
            .is_none()
    );
    let detail = subtitle_response(
        subtitle_admin_request(&app, &auth, "GET", &detail_path, Value::Null).await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(detail["subtitle"]["id"], subtitle["id"]);
    let impact = subtitle_response(
        subtitle_admin_request(
            &app,
            &auth,
            "GET",
            &format!("{detail_path}/delete-impact"),
            Value::Null,
        )
        .await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(impact["media_count"], 2);
    let removed = subtitle_response(
        subtitle_admin_request(&app, &auth, "DELETE", &detail_path, json!({"version": 7})).await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(removed["deleted_media_count"], 2);
    for slot in ["video", "subtitle"] {
        let path = detail[slot]["local_path"]
            .as_str()
            .unwrap()
            .strip_prefix("/media/")
            .unwrap();
        assert!(!root.as_ref().join(path).exists());
    }
}

/// 验证发布剧集内的草稿单集可用 SSA 替换 WebVTT，且层级删除同步收回字幕。
#[tokio::test]
async fn ssa_episode_upload_checks_parent_version_and_cascades_removal() {
    let db = database().await;
    let root = TempRoot::new();
    let app = app::build(db.clone(), &config(root.as_ref()))
        .await
        .unwrap();
    let auth = credentials(&app).await;

    for deletion in ["subtitle", "episode", "season", "series"] {
        let series_id = Uuid::new_v4();
        let season_id = Uuid::new_v4();
        let episode_id = Uuid::new_v4();
        db.execute_unprepared(&format!(
            "INSERT INTO series (id, name, status) VALUES ('{series_id}', 'Series', 'published');
             INSERT INTO season (id, series_id, number) VALUES ('{season_id}', '{series_id}', 1);
             INSERT INTO episode (id, season_id, number, name) VALUES ('{episode_id}', '{season_id}', 1, 'Pilot')"
        )).await.unwrap();
        let path = format!("/api/admin/media/episodes/{episode_id}/subtitle");
        let added = subtitle_response(
            upload_test_subtitle(
                &app,
                &auth,
                &format!("{path}?version=1&series_version=1"),
                "original.vtt",
                "text/vtt",
                VTT,
            )
            .await,
            StatusCode::OK,
        )
        .await;
        assert_eq!(added["version"], 2);
        assert_eq!(added["series_version"], 2);
        let original = Uuid::parse_str(added["id"].as_str().unwrap()).unwrap();
        let original_asset = media_asset::Entity::find_by_id(original)
            .one(&db)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            upload_test_subtitle(
                &app,
                &auth,
                &format!("{path}?version=2&series_version=1"),
                "stale.vtt",
                "text/vtt",
                VTT,
            )
            .await
            .status(),
            StatusCode::CONFLICT
        );
        assert_eq!(
            upload_test_subtitle(
                &app,
                &auth,
                &format!("{path}?version=2"),
                "missing-parent.vtt",
                "text/vtt",
                VTT,
            )
            .await
            .status(),
            StatusCode::BAD_REQUEST
        );
        assert!(root.as_ref().join(&original_asset.storage_key).exists());
        let new = subtitle_response(
            upload_test_subtitle(
                &app,
                &auth,
                &format!("{path}?version=2&series_version=2"),
                "updated.ssa",
                "text/x-ssa",
                SSA.as_bytes(),
            )
            .await,
            StatusCode::OK,
        )
        .await;
        assert_eq!(new["version"], 3);
        assert_eq!(new["series_version"], 3);
        assert_eq!(new["mime_type"], "text/x-ssa");
        assert!(!root.as_ref().join(&original_asset.storage_key).exists());
        assert!(
            media_asset::Entity::find_by_id(original)
                .one(&db)
                .await
                .unwrap()
                .is_none()
        );
        let new_id = Uuid::parse_str(new["id"].as_str().unwrap()).unwrap();
        let new_asset = media_asset::Entity::find_by_id(new_id)
            .one(&db)
            .await
            .unwrap()
            .unwrap();
        let series_path = format!("/api/admin/series/{series_id}");
        let detail = subtitle_response(
            subtitle_admin_request(&app, &auth, "GET", &series_path, Value::Null).await,
            StatusCode::OK,
        )
        .await;
        assert_eq!(
            detail["seasons"][0]["episodes"][0]["subtitle"]["id"],
            new["id"]
        );
        let season_path = format!("{series_path}/seasons/{season_id}");
        let episode_path = format!("{season_path}/episodes/{episode_id}");
        if deletion == "subtitle" {
            let stale = subtitle_admin_request(
                &app,
                &auth,
                "DELETE",
                &format!("{path}?version=3&series_version=2"),
                Value::Null,
            )
            .await;
            assert_eq!(stale.status(), StatusCode::CONFLICT);
            for status in ["published", "archived"] {
                db.execute_unprepared(&format!(
                    "UPDATE episode SET status = '{status}' WHERE id = '{episode_id}'"
                ))
                .await
                .unwrap();
                let response = upload_test_subtitle(
                    &app,
                    &auth,
                    &format!("{path}?version=3&series_version=3"),
                    "draft-only.vtt",
                    "text/vtt",
                    VTT,
                )
                .await;
                assert_eq!(response.status(), StatusCode::CONFLICT);
                let response = subtitle_admin_request(
                    &app,
                    &auth,
                    "DELETE",
                    &format!("{path}?version=3&series_version=3"),
                    Value::Null,
                )
                .await;
                assert_eq!(response.status(), StatusCode::CONFLICT);
            }
            assert!(root.as_ref().join(&new_asset.storage_key).exists());
            db.execute_unprepared(&format!(
                "UPDATE episode SET status = 'draft' WHERE id = '{episode_id}'"
            ))
            .await
            .unwrap();
            let removed = subtitle_response(
                subtitle_admin_request(
                    &app,
                    &auth,
                    "DELETE",
                    &format!("{path}?version=3&series_version=3"),
                    Value::Null,
                )
                .await,
                StatusCode::OK,
            )
            .await;
            assert_eq!(removed, json!({"version": 4, "series_version": 4}));
            let detail = subtitle_response(
                subtitle_admin_request(&app, &auth, "GET", &series_path, Value::Null).await,
                StatusCode::OK,
            )
            .await;
            assert_eq!(detail["seasons"][0]["episodes"][0]["subtitle"], Value::Null);
        } else {
            let delete_path = match deletion {
                "series" => {
                    db.execute_unprepared(&format!(
                        "UPDATE series SET status = 'archived' WHERE id = '{series_id}'"
                    ))
                    .await
                    .unwrap();
                    series_path
                }
                "season" => season_path,
                _ => episode_path,
            };
            let impact = subtitle_response(
                subtitle_admin_request(
                    &app,
                    &auth,
                    "GET",
                    &format!("{delete_path}/delete-impact"),
                    Value::Null,
                )
                .await,
                StatusCode::OK,
            )
            .await;
            assert_eq!(impact["media_count"], 1);
            let removed = subtitle_response(
                subtitle_admin_request(&app, &auth, "DELETE", &delete_path, json!({"version": 3}))
                    .await,
                StatusCode::OK,
            )
            .await;
            assert_eq!(removed["deleted_media_count"], 1);
        }
        assert!(!root.as_ref().join(new_asset.storage_key).exists());
        assert!(
            media_asset::Entity::find_by_id(new_id)
                .one(&db)
                .await
                .unwrap()
                .is_none()
        );
    }
}
