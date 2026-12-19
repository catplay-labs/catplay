//! SHA digests over contiguous or fragmented messages without heap allocation.

mod sha1;
mod sha256;
mod sha512;

pub use sha1::{sha1, sha1_parts, sha1_salt};
pub use sha256::{sha256, sha256_parts, sha256_salt};
pub use sha512::{sha512, sha512_parts};

// Full blocks are borrowed directly. Only blocks spanning slices and the
// final padding need a buffer. The trailing bit count occupies 8 or 16 bytes.
fn blocks<const N: usize>(parts: &[&[u8]], mut compress: impl FnMut(&[u8; N])) {
    let mut tail = [0; N];
    let mut used = 0;
    let mut len = 0u128;
    for mut part in parts.iter().copied() {
        len += part.len() as u128;
        if used != 0 {
            let take = part.len().min(N - used);
            tail[used..used + take].copy_from_slice(&part[..take]);
            used += take;
            if used < N {
                continue;
            }
            compress(&tail);
            part = &part[take..];
        }
        let (full, rest) = part.as_chunks::<N>();
        for block in full {
            compress(block);
        }
        used = rest.len();
        tail[..used].copy_from_slice(rest);
    }

    let length_offset = N - N / 8;
    tail[used] = 0x80;
    tail[used + 1..].fill(0);
    if used >= length_offset {
        compress(&tail);
        tail.fill(0);
    }
    let bits = (len * 8).to_be_bytes();
    tail[length_offset..].copy_from_slice(&bits[bits.len() - N / 8..]);
    compress(&tail);
}

#[cfg(test)]
pub(crate) fn to_hex<const N: usize, const M: usize>(bytes: &[u8; N]) -> [u8; M] {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    assert_eq!(M, N * 2);
    let mut out = [0; M];
    for (pair, &byte) in out.as_chunks_mut::<2>().0.iter_mut().zip(bytes) {
        pair[0] = HEX[(byte >> 4) as usize];
        pair[1] = HEX[(byte & 15) as usize];
    }
    out
}

#[test]
fn fragmented_messages_match_reference_at_block_and_padding_boundaries() {
    let input: [u8; 513] = core::array::from_fn(|i| (i * 73 + 1) as u8);
    // Python hashlib over each contiguous prefix, independent of chunk size.
    for (len, h1, h256, h512) in [
        (
            0,
            *b"da39a3ee5e6b4b0d3255bfef95601890afd80709",
            *b"e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
            *b"cf83e1357eefb8bdf1542850d66d8007d620e4050b5715dc83f4a921d36ce9ce\
               47d0d13c5d85f2b0ff8318d2877eec2f63b931bd47417a81a538327af927da3e",
        ),
        (
            1,
            *b"bf8b4530d8d246dd74ac53a13471bba17941dff7",
            *b"4bf5122f344554c53bde2ebb8cd2b7e3d1600ad631c385a5d7cce23c7785459a",
            *b"7b54b66836c1fbdd13d2441d9e1434dc62ca677fb68f5fe66a464baadecdbd00\
               576f8d6b5ac3bcc80844b7d50b1cc6603444bbe7cfcf8fc0aa1ee3c636d9e339",
        ),
        (
            55,
            *b"92b4988a043af0afe92579d347b4ed586e67c4ee",
            *b"369936b8a33383b291f1849ec16ef1f5fcd1f3a99cabc049bac9ed4b1fe6874c",
            *b"7af1d79f94cbb3cbfc6f098114dcb22845c723726230bf3c11281f085bc23348\
               cef9a9bb6370ef044a57b07fc3e62a0857ee70566b778722edb1c0b392f1733f",
        ),
        (
            56,
            *b"eede5ad92c5601c9a71b5556e6aa664e508ac4a7",
            *b"266ff8cd8e7ab34b695179933210de22e6df32cc51ec70c4e8cfaec19d0b9512",
            *b"0c9a6ab6dd7a9fcf362afe2a374ddf04599ad61306cbd5c9095eb6510eaa02d0\
               1bb2df53cad1d50110073faff5583c01e3ab4f4d28a740b0eeba589d031df6b3",
        ),
        (
            63,
            *b"2fdcd904c0cada49ca0592741c77678f72fa1e25",
            *b"2b340ea6ec6fb36aa19c384a0cc92622c4ef8027d009b4555023482129fecedb",
            *b"04b6fffe9fa02dfd00adbfe6d9cac1f9eef7b5a5ffaba5c45691ebed3965342c\
               de218badd2b9cdd497ed6ec4752734bcac49af211c4c71d430ffa9d9c890d013",
        ),
        (
            64,
            *b"ec4149c758416481578590a68f9a4c73fbb70519",
            *b"bc5251f890b3567db1b09b4e532150d3de74797b36ab615e9b597b63cfd017a9",
            *b"0e682e5f0e7b1161938ca9e0d723a7bbbe14ffab719e3170240bda12a53e575d\
               5d013024fe732d090356d45c118dd1021fdd17ffa4b92d0d922a7c5e6b6d4f7c",
        ),
        (
            65,
            *b"dc9c0c4fd22a4434d9e034bcdda770cd8f6d0eb1",
            *b"5aa233a6ffcb1f6e4a9341bd9861b248b235b3619aeba5a15fa0049b752fce41",
            *b"8b497d2cf0182f537bbbf6a6ae226257e02db20b00db3e9056a6e637ff57fb25\
               0df3ea406b539109d565d5b011711d7974b62b02da365536bb2d1a75a438d649",
        ),
        (
            111,
            *b"e116cbad9a9666214a080927f4bc285c46db359b",
            *b"53977279e236b9d8a86048de2b4d781d630f551598b9b3698e4500b05bbe33df",
            *b"6d790356a67754ecdac0abc02c83bad94f0c7069e01505762c7e709bc7f8aa21\
               71f84753f880ad6b36ddd0bee88e78491e8b01819d66a45662c7f34fb821b436",
        ),
        (
            112,
            *b"1be16b38ae1cbbfb1043dd3d3c808dc76a7372cc",
            *b"deef5b4c092f5836c86340149c46036db39838908a450dbc181a6be83cad5c76",
            *b"3daddef47ea74c55bd3ef2007c7cc088f101ea97ad434805e99cc878e8245d47\
               0e941a4e6153c07fef32feb6c5d008e4b6d7ed558dc9aa886ffd304754fe3538",
        ),
        (
            119,
            *b"61f79a18279dcf9353766e6f7e22400382fbbf00",
            *b"90048c362742140b396ee1f62adf87c847f727bd4afd4df342312022e9ff27cf",
            *b"5cfce889c5936b729bd79af373591e4c661dcd965e60e16a44130d15de910552\
               ad7974539d374af430b271137032ac32c51bd1008f154133ea739c225af1171e",
        ),
        (
            120,
            *b"038529248f9a538f6fbd4477ef455b13ac9045bd",
            *b"579b72acf06d2c06a25fa1f7b8524ecfeb6dbadac07ee176b963123558a4019c",
            *b"5d4f13792f6569f4919c47231fa74beea991cb2bcb1a2106e482e370f074ed98\
               e7e7c59d2b106248cfafcbc4171c8e426504a5e598e6c3896cf8ee04ecc45271",
        ),
        (
            127,
            *b"1ddda937c9dbfac1dc7f48a651374c1a1d550e00",
            *b"a9896e5c6a1526dd85c65312d577620ffed8dd9ea0629a7acf2ba842b1e36074",
            *b"153b83e7fd95f1af45cc616b84d282ad9cde2383e36153403f67149366b9c02f\
               df75f76551a7bf3904332958751ee91cc7f17e317f834e23aa93a381162cbbf8",
        ),
        (
            128,
            *b"504882ee23326b4af90c47d8f803353291706dfa",
            *b"aaf8e9c3d731d95a49752e5bd4dcd8fe04d0273f33075eb1f4f9b6a937319971",
            *b"971a15b4789dce1d521f12ef1c615a1f5d4cd7c2ed2901d972ea8569d932af73\
               8b81f4f9c30ffddbb306f080fd62d24543c766df271f5dc5462c1322dcc98e13",
        ),
        (
            129,
            *b"455b403d761a5417436d6eab9aff624039778a23",
            *b"0f56f757649fce2878615469f593a52dd09f3ee36f3506d7a6e00ee6ad4bf657",
            *b"bf3cdfdf76bd525645fecf6fec092b5b7f2859762922f3cca0b2721cb6eaa6ac\
               cdea588bc4adabbf9e74ba5e7c9a23ef9542c857de74c728b11803dd5b591ed8",
        ),
        (
            239,
            *b"05b7bd704dcdc72490b0965ef6218a251abdc216",
            *b"b1fdc23656deba03d6fd0396d98402bd25944144212ccb4e56f49e068e6b50c5",
            *b"6ba2b173ded9f7ffed52438cce289bf04bd8cca19ef39860ee87a349e5f9bb07\
               d2b44f5511b3ce25c6dcad00c342c8ab1de51b7e13bd52b442d43667d1544f07",
        ),
        (
            240,
            *b"1111d0972b15b83832666cf12fbb7bc9b1f06d74",
            *b"0802da293e256eb1976e2cde120a542b60476bf6dd0225524af93df2b2c70f3c",
            *b"c17bdefa8f2338636b5181f6bfe92c672ede6cc638fbe260f590216098943a26\
               8281edc1cac684a9d912b4a5e4c37fad96a9c6ac155162c2bc0c59e9ece3d242",
        ),
        (
            255,
            *b"567e47f69df3855c3e2575dbac4302aa15cd6114",
            *b"64074e528c7757fa05352e8e0d89ef57d37ad389d5b7a2b766f584d44bbfe657",
            *b"62308111d00c7b70a191f4a4434051b63b7a56aefdddd54ea4c540445f672370\
               41322073eaa8a6e6d5465aafa548d4b626d25245a3858dcd24f513d6ccd939f0",
        ),
        (
            256,
            *b"dae2b549bf868e0b2dfd2695cf47d6e01cb4d45a",
            *b"d587e7bc04606e78d967b45306dce20f43823545af60fb84aea8e035d9f451a8",
            *b"1f115aab92164650da68ce507039961af935d037de8488b3fd5c79cf23caba4c\
               91ef38a09643c8527b7fd3057775d6f58fd45a7fd6416498d32194f39cccd97d",
        ),
        (
            257,
            *b"795b98dcb6719e71686dbd652acd27422c3f9c94",
            *b"eb1861fbdeb513b657f7b34bb831d9dd7cffd320fbd126971b04336eb9d32787",
            *b"0b975396c66fabb6c64c58a1d84790b171a4d8ed5ec4fd8224172db6a1d0050f\
               0b1013b7fb122a299f0f70478949c32669dc9c42c5ac46d126cc95c9793a0a1b",
        ),
        (
            513,
            *b"41306b9049f076cfa2ffddce2e562641c6a8ab70",
            *b"a6a2aa783877282e3f2948fb69d74a4a5e292224276e6aaba395b093b0b16a66",
            *b"5c9b07728c4ed4ab1e4fbffe68015c72f9ff54887c51c9e2400bbf15d501d263\
               70122af951d12ede6b6de998241cfe9c4c563a266fe745d456b69eb35bf54a3f",
        ),
    ] {
        let data = &input[..len];
        for size in [1, 7, 63, 64, 65, 127, 128, 129, 513] {
            let parts: Vec<_> = data.chunks(size).flat_map(|part| [part, &[]]).collect();
            assert_eq!(to_hex(&sha1_parts(&parts)), h1, "len={len} size={size}");
            assert_eq!(to_hex(&sha256_parts(&parts)), h256, "len={len} size={size}");
            assert_eq!(to_hex(&sha512_parts(&parts)), h512, "len={len} size={size}");
        }
    }
}
