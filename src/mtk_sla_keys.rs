//! MediaTek BROM SLA (Security Lock Authentication) RSA keys.
//!
//! Source: [`bkerler/mtkclient`](https://github.com/bkerler/mtkclient)
//! `mtkclient/Library/Auth/sla_keys.py` (`brom_sla_keys`, GPLv3, B. Kerler).
//! Every `d`/`n`/`e` triple here is byte-for-byte the same as that file — the
//! audit compared all 36 keys against upstream and found no value drift.
//!
//! # Provenance
//!
//! Upstream records a `vendor` and optional DA codes per key; this module keeps
//! both so the corpus stays auditable. `provenance` separates the two kinds:
//!
//! - [`Provenance::Artifact`] — traceable to a named vendor artifact
//!   (`IMG_AUTH_KEY.ini`, a preloader `oemkey.h`, a tool's `sla_prvk.pem`).
//! - [`Provenance::Codename`] — only a vendor codename (`MTK_*`, `MPK_*`,
//!   `OPK_*`, `ST513`, `G13`, ...) is known; the artifact it came from is not.
//!
//! # Liability policy
//!
//! These are vendor RSA private keys that leaked through firmware and tooling.
//! They are published by mtkclient under GPLv3; this file carries the same
//! attribution and is not relicensed. Keeping the corpus compiled in is a
//! deliberate decision documented in `operations/device_research/mtk_sla_keys.md`:
//! without the keys, BROM SLA cannot be answered on locked devices at all.
//!
//! Operators who need a conservative posture can set
//! `MTK_SLA_KEY_POLICY=sourced`; SLA then only answers with the four
//! artifact-sourced keys (fewer devices unlock, nothing is invented). The
//! default (`all`) keeps upstream behaviour.
//!
//! `mtk-sla-keys` prints this corpus as JSON (name, vendor, DA codes,
//! provenance, key bits, SHA-256 fingerprint) for review.

use serde_json::json;

use crate::util::sha256_bytes;

/// Where the key material can be traced to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Provenance {
    /// Traceable to a named vendor artifact (preloader file, tool binary).
    Artifact,
    /// Only a vendor codename is recorded upstream; the artifact is unknown.
    Codename,
}

impl Provenance {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Artifact => "artifact",
            Self::Codename => "codename",
        }
    }
}

pub struct SlaKey {
    pub name: &'static str,
    /// Vendor/owner recorded upstream (`Generic`, `Alcatel`, `Motorola`, ...).
    pub vendor: &'static str,
    /// DA/marketing codes upstream associates with the key (empty = generic).
    pub da_codes: &'static [u32],
    pub provenance: Provenance,
    pub d: &'static str,
    pub n: &'static str,
    pub e: &'static str,
}

pub const BROM_SLA_KEYS: &[SlaKey] = &[
    SlaKey { name: "IMG_AUTH_KEY.ini", vendor: "Generic", da_codes: &[], provenance: Provenance::Artifact, d: "4bd992e9a2230cd2abef49e4f6a7e11d7e2add24847787b320239829c560d5eab94b8304317c938e9358e94758ae60d9b13f2913dd1a749a9941facafab574d70ebbfbcc0133a4be2134cba3ce7ee18a6d3cc98d33dab06aeee512f405a3248ea316abc31a2758d4c5a7b9dfcc02c2508a492ef3760a0d4cda827cffcadd11ed", n: "5fff0b70d5de3fc5bf41cb824b4bfd14820571ce57edd3e7c668cc570e718db07dcc7a6cacd0e80dadc38aa33db37816839d97980df3e577a6e0b1169d708071e17dd259cfe538dbda804a2fc07d795841f2f59dee023a9919360d0a3f4647fdf5657d9fc5944c8bfa2802336ba23afdcde8d546e8806eb532aa7f95a01d8dd1", e: "010001" },
    SlaKey { name: "ROWAN / 0_2048_key.pem / CHIP_TEST_KEY.ini / lk/files/pbp/keys/toolauth/sla_prvk.pem", vendor: "Generic", da_codes: &[], provenance: Provenance::Artifact, d: "9976537029b4362591c5b13873f223de5525d55df52dde283e52afa67f6c9dbf1408d2fb586a624efc93426f5f3be981f80e861ddd975a1e5e662db84f5164804a3ae717605d7f15866df9ed1497c38fdd6197243163ef22f958d7b822c57317203e9a1e7d18dad01f15054facdbddb9261a1272638da661fe4f9f0714ecf00e6541cc435afb1fd75a27d34b17ad400e9474ba850dafce266799caff32a058ff71e4c2daacaf8ba709e9ca4dc87584a7ffe8aa9a0a160ed069c3970b7dae3987ded71bd0bc824356987bd74363d46682c71913c3edbdb2a911f701f23aee3f8dd98180b5a138fd5ad74743682d2d2d1bb3d92786710248f316dd8391178ea81", n: "d16403466c530ef9bb53c1e8a96a61a4e332e17dc0f55bb46d207ac305bae9354eaac2cb3077b33740d275036b822db268200de17da3db7266b27686b8970b85737050f084f8d576904e74cd6c53b31f0bb0cd60686bf67c60da0ec20f563eea715cebdbf76d1c5c10e982ab2955d833de553c9cdafd7ea2388c02823cfe7dd9ac83fa2a8eb0685abdab56a92df1a7805e8ac0bd10c0f3dcb1770a9e6bbc3418c5f84a48b7cb2316b2c8f64972f391b116a58c9395a9ce9e743569a367086d7771d39fec8ebbba3dd2b519785a76a9f589d36d637af884543fd65bac75be823c0c50aa16d58187b97223625c54c66b5a5e4dbaeab7be89a4e340a2e241b09b2f", e: "010001" },
    SlaKey { name: "SetRsaKey in libsla_challenge.so, secure_chip_tools/keys/toolauth/sla_prvk.pem V5", vendor: "Generic", da_codes: &[], provenance: Provenance::Artifact, d: "8e02cdb389bbc52d5383ebb5949c895b0850e633cf7dd3b5f7b5b8911b0ddf2a80387b46faf67d22bc2748978a0183b5b420ba579b6d847082ea0bd14ab21b6ccca175c66586fce93756c2f426c85d7df07629a47236265d1963b8354cb229afa2e560b7b3641ddb8a0a839ed8f39ba8c7cdb94104650e8c7790305e2ff6d18206f49b7290b1adb7b4c523e10ebf53630d438ef49c877402ea3c1bd6dd903892fd662fbdf1dff5d7b095712e58e728bd7f6a8b5621175f4c08ebd6143cdacd65d9284dffecab64f70fd63182e4981551522727a2ee9873d0db78180c26553ad0ee1caaa21bcebc5a8c0b331fe7fd8710f905a7456af675a04af1118ce71e36c9", n: "c43469a95b143cdc63ce318fe32bad35b9554a136244fa74d13947425a32949ee6dc808cdebf4121687a570b83c51e657303c925ec280b420c757e5a63ad3ec6980aad5b6ca6d1bbdc50db793d2fddc0d0361c06163cff9757c07f96559a2186322f7abf1ffc7765f396673a48a4e8e3296427bc5510d0f97f54e5ca1bd7a93ade3f6a625056426bdfe77b3b502c68a18f08b470da23b0a2fae13b8d4db3746255371f43306582c74794d1491e97fde504f0b1ecac9ddef282d674b817b7ffa8522672cf6281790910378febfa7dc6c2b0af9da03a58509d60aa1ad6f9bfdc84537cd0959b8735fe0bb9b471104b458a38df846366926993097222f90628528f", e: "010001" },
    SlaKey { name: "bootloader/preloader/platform/mt6781/flash/custom/oemkey.h V6", vendor: "Generic", da_codes: &[], provenance: Provenance::Artifact, d: "607c8892d0de8ce0ca116914c8bd277b821e784d298d00d3473ede236399435f8541009525c2786cb3ed3d7530d47c9163692b0d588209e7e0e8d06f4a69725498b979599dc576303b5d8d96f874687a310d32e8c86e965b844bc2ace51dc5e06859ea087bd536c39dcb8e1262fdeaf6da20035f14d3592ab2c1b58734c5c62ac86fe44f98c602babab60a6c8d09a199d2170e373d9b9a5d9b6de852e859deb1bdf33034dcd91ec4eebfddbeca88e29724391bb928f40efd945299dffc4595bb8d45f426ac15ec8b1c68a19eb51beb2cc6611072ae5637df0aba89ed1e9cb8c9ac1eb05b1f01734db303c23be1869c9013561b9f6ea65bd2516de950f08b2e81", n: "b243f6694336d527c5b3ed569ddd0386d309c6592841e4c033dcb461eea7b6f8535fc4939e403060646a970dd81de367cf003848146f19d259f50a385015af6309eaa71bfed6b098c7a24d4871b4b82aad7dc6e2856c301be7cdb46dc10795c0d30a68dd8432b5ee5da42ba22124796512fca21d811d50b34c2f672e25bcc2594d9c012b34d473ee222d1e56b90e7d697cea97e8dd4ccc6bed5fdaece1a43f96495335f322cce32612dab462b024281841f553ff7ff33e0103a7904037f8fe5d9be293acd7485cdb50957db11ca6db28af6393c3e78d9fbcd4567debca2601622f0f2eb19da9192372f9ea3b28b1079409c0a09e3d51d64a4c4ce026fad24cd7", e: "010001" },
    SlaKey { name: "MTK_U91", vendor: "Alcatel", da_codes: &[], provenance: Provenance::Codename, d: "8553e31d7a73f6c9294e961815c23f31f2b5ea1116e3c613ae12b26cf285e4c5ca0e2dc8e17d52f96b30cef6ad544e43205933f20ad17eb8712097aaa23116c68eb6328980b8ba26706105656fa65315688b8232758607b8936d0abc27dbc97d94e95b4f1957fd1965082e5849c4185ebba8afc7d558d4f5f001ac5363423ac1", n: "9a97c44b0768424b6bbb0b6aa987a2d373448c6fee1f61fb81f8cf53d70856f0f77e76c06a6901de90ed3b4d9ad4b9e04eaed42e5657bf2fccf390fe9f5abe1abe8575f07916da69acef95d38874223ec51cb501148a1feea2be2b8ccda08672aa423a4099203c6aa4777fed7353c57696b8e0d4020bd6930b828b9846a454cd", e: "010001" },
    SlaKey { name: "MTK_OTMINI", vendor: "Alcatel", da_codes: &[], provenance: Provenance::Codename, d: "6bc0e84b4f38415bc575dd0d5248c2d182ec55e2ba7a11dfe86815155c709a25bbe34fafa6a9c19344adcfb32eb3d2eca465c2dc0fd7528a00cc268c6657cdff0b0da1b2ac6a95b94865facb7e1494cedf44358e29ec7e8f091172e4ef29856d1f45032aa644efc273f141c10cb8281a12cebe202b65f176e1a145c326d75841", n: "bc7b5107bcf46c2cd7758f4bd4d4e9f06b731d9cff383dffe48156d1ad91ff74a7925fa3027669766b3d4c6e28c1c9310194c34a59e672c8ced38588e998d7b162889dcf06668345f93e4efca34b5fee5bb57dfc38d7623a48f31b382de2db656ec1f3b5267a9a8f5e441c61448a283e4717ace6983d01b163e34f959c9972cd", e: "010001" },
    SlaKey { name: "ST513", vendor: "Alcatel", da_codes: &[], provenance: Provenance::Codename, d: "9ea0f7256bcca9099e5db80757a5f3ddeb3292475c01d2e6eaff8da905d9537a5875e874d26872a8c04b552dd310f194ef5a5ea445a50d5c1e6670e5126ef01e5fb1af24a67d07b5a9f72197bc66d5743faab54759fbedcf1fd8ac1aabede2c6fb29601b4734334db92a92fc25f7ed8700d307b74a2c435c9ce5b5caba4b3801", n: "df836c16bc8e129dac8e6efcd3f41636981687c29c465b481cbe874ffb14d592de024b70f4fa20ad96c96e4e3eded3625f314dedb4d8635782f6d668d04ab1167982229e03ede17a7857a22cbf72444a6bee2bba54f32099e0eabe654c3da4933926db4d97dcaeb68236df4b3e51bd3c4bfa8b2d47c2534405e4f1c1d43e1069", e: "010001" },
    SlaKey { name: "MPK_U7", vendor: "Alcatel", da_codes: &[], provenance: Provenance::Codename, d: "c5829b5bc34253f090db831f5085cd5a6f88da7f6f90e3a3cb6fff6e53218c5a616719971b3f64ef02de526719a7b709978bf1ed48c821981b32ea77c9e536bbda206fad74946d02a20d17120f89419b0daee2d8a47275768930ad53c876afebffb6805483c1ddcf6c19f3566f0de494838afb51b18080beff66364de5294581", n: "db0b6e89fabdc24e6e7379d25b0c402686537ab6375d8b2407beaf44cbbef27e04e90b556801bbce5eee2a7ec636ac825667dae3578eb7bbb66701bc62ee86f28fc14d57e8637a2ddcee00cc3ab87dff4155250c2dbde9ae62f3d7a9d5e4a265fb0a8b23c082be263d7788e44d59780b47a31b25dc588f81902be419f917933b", e: "010001" },
    SlaKey { name: "MTK_U8", vendor: "Alcatel", da_codes: &[], provenance: Provenance::Codename, d: "76ca90a16bcf7552db2b716b8531fe5617bfe86635627647e3d27291fdf47e67ba8f953ac362dbbce2977f05a9f24aff4250f8f3a14d3ef09b7b99c9384aad0c53104f87b47d7daea3ca725beb233d127ec342ce0619b16bd3d5e44371cffce9f23178ff48dd42fc4450ccdb3e2d63437ef9dfc0296b12840ae85d472cf0135d", n: "9bc517a0dfa87a7e240000c5f42cf31905ab93d4bcb95694dee85282867d5c83270aea0b0948d66eb39d8500aa6c8b1069b8ee784f75948958f7bbf627d6ed5f286fd3bd4df60a6c9490cb319448b22765aba9329820eec50f62f1ca0b6b3322aa27747b26855a1f1719cf0c4060c9f5a6a3a60ec60fe6e04e7b044e5da994e9", e: "010001" },
    SlaKey { name: "MPK_U91", vendor: "Alcatel", da_codes: &[], provenance: Provenance::Codename, d: "8553e31d7a73f6c9294e961815c23f31f2b5ea1116e3c613ae12b26cf285e4c5ca0e2dc8e17d52f96b30cef6ad544e43205933f20ad17eb8712097aaa23116c68eb6328980b8ba26706105656fa65315688b8232758607b8936d0abc27dbc97d94e95b4f1957fd1965082e5849c4185ebba8afc7d558d4f5f001ac5363423ac1", n: "9a97c44b0768424b6bbb0b6aa987a2d373448c6fee1f61fb81f8cf53d70856f0f77e76c06a6901de90ed3b4d9ad4b9e04eaed42e5657bf2fccf390fe9f5abe1abe8575f07916da69acef95d38874223ec51cb501148a1feea2be2b8ccda08672aa423a4099203c6aa4777fed7353c57696b8e0d4020bd6930b828b9846a454cd", e: "010001" },
    SlaKey { name: "MTK_6577_HUIZHOU", vendor: "Alcatel", da_codes: &[0x6577], provenance: Provenance::Codename, d: "3d6ff33ae0ec1d029db4a6fb9ca3e41890f5cb5a53bfc0ab3cb2053d85243c7715a07ebfad719bea67c252a223ad0fe65074a5d26ea14ba63ff8d92e553e879b6ce51e065f05b23e5d27deed116ec751c9556ea0cec11e80f3bd206da9e9072fbe1695b19a8a9fcb576f00f7a268df8d6d262127ab3f3246941004f25534ac8d2f418815d15f4a5a663a2f1383115cb3e8bd263ebcd92c5bd1b92644497e15a1b41e77e648cac179182d83c496728fb52b9a1c600954ad0c3eac5d4633d519c88daf775fe090c2f2568c7c91a8938a2859245f100fce764033147d84d79075a81331ecdd170d2541832ab9161dc473cadc1dfbc17df2be89fa6d6c13d9db3611", n: "ac2a2c19bf4beef4272df8899cb648f90453e53faa1dd8143327978620ec74e6068a8fd051fac856a59ff0a2f3051b7512f55fcd6eea57262a5a24e141b2a9c105509b79976b952a4cfa0367535aa1db83290f18f62e2f604bfd5fee3fb6fa863ca5546e359e0348937e5b62e47f645e9552ebd2e7e516c13a192a6075c55351192dd545dd90c34fa28c695d6643a2449c0c7acc9d003b9bb4f9d249bc19beb8ffdc2d6115260499156461eea896361aac9a24ace3bf6c81db3e8c32fd6d74d876882382618c7ae920ce63b0c33a3ed6a59642acdcdccd68f2e84f6b1dfe8e4dd33fd78208c750f877a8eddbf32b7f6cd28bc7f62a79e1281cad49b29ea1aeeb", e: "010001" },
    SlaKey { name: "MTK_S_2019", vendor: "Alcatel", da_codes: &[], provenance: Provenance::Codename, d: "68d01875ee507057075dd8cf2e3007aebeaf767f350c130684911c483eb918a5e235ab71c2eaec62aa7bbeecdac518cb8962272e83a2943cb0e486b66da8e244fbf3e3d8e4a065198032fdb045f011784127cdfd63d285f7f20dcc37b0ebbdc8b49020b9a16333f196e8e3e8246835b1e76615985ba6e221241d096cc5bdd7336d8b22704dc1576ae0ac252fea8dab129756a609f347d60e25d8d085cf0c8775631d3c0e54e50fc67dff2c55148b4e78cf36987febb23e14ffc1da9cb0adfc139d509826aa98f6fe0e25ec6ab6442e5a7cebbe6454ff06b897467512cdd8f0460201125d0bc9cc2bae259840722ae56d16b06f9e0515a2d128a23b5b0a1896e1", n: "e4607e6cf78f5e4857bdaea441f8ddd35a7576f552b4ad2c8b4ee7f578c0590d747b049bb5014e06f8350dc6b78d5e0ddff1b4bb8af695e4a338a154596555738cccbe6b58eb43ae221df9babfe9dda6ca770c25ab42ff986f946756b46ec553daf7616f2843dcd6a48f48d9011c050e7ed11c99f61624f057695d622088f868bf6a3966f25bd8ad58db81623fd63f2b91f3ded1a5be0efb69a64bb40d8bbfc251d9c32fbf0a1bad516751e9e04439392c59ba6f856b5c0bebe0dcc67d7d4f25da5342aba94680583ed76d94823c6f62e5e7484f7e2d2a467d167ad3f5647f958dbba3eb66f756c851a55138d1ce465333592969470fa8652df2e38bc380ff4f", e: "010001" },
    SlaKey { name: "MTK_6577_SHENZHEN", vendor: "Alcatel", da_codes: &[0x6577], provenance: Provenance::Codename, d: "6d209285b39ee78c7cfa17a34473855463c8a42d7b494ff0d6885c16d672aed0219193ef388b5aafb3ab10bef394d6fb7831b122ce47564abb084f68f3f7be113bcfc4e8ad3774fbc8eaa8a6fe030e96a56022cd0891f59eb2564ffa2700056e50a8cce72357d3f7ac7ef7b4fdaa69e0ceae1ab3d0f5b90e00414a3cd7bd17afc3b6463ef43bfd22788b68fcfcc2964421b1b622907d8c75e8d83193a579e50c26b0beb93e53e2888cfddafefa03c368c68e6d357087f1bf0800e1bb4f0fc97c092a7e7098cb60cad71e292b506c0cd1f428aff3192da6818351a780aa1b4cce0dccd15adad815b610f445a6571d3c65d2c44da9057b5c8970cded0dfc3072c1", n: "a29274e3085c260de63f571646cd2c69737ba5a0bf604ad31cf6a86d6a9e08dc931ecdddb7404f4c9255c72b5debdb69114146bdd7edf6b38505b19c4d18eb0e71516d4faa871cbe1d2e24e15c1877b33587a8bdd1e7dfe1b17235d1ac431c27cae07804014c287fbf2479e6b4b80665898f7cbaa7edcf23daa8dd95f63039fe7eb641ad7c05e221d29adc62cf84893ffc6acfd44a9d2cd60d5e0f94d1c29d317bbddb3f5a324648069c72857cfc708fc9bd8a3f7a98051fa9835af1f9c71d80236334ea51cbd52e57e5a7950beb394d9c97bcc32591d9700106b0abfe1dd2db9617fb7dd2eaa3885630c3ce1dfcf087c814b480f30c411f3071f12aedee4077", e: "010001" },
    SlaKey { name: "MTK_S_2022", vendor: "Alcatel", da_codes: &[], provenance: Provenance::Codename, d: "3be4c4d89124e53d12cdc922c0c6571224e8925fba160186068855c5032de6655be49233899432008faef8ba5037f1a0b237e169f6f9f05be2694bf53d04b44507fceb1480007d2f49c8191ced7528e6b4fb06070851c85f2025ccb60271631def9f831822b351ed17ca9a165aae97516a6c3940971d17e927f3befb43432c1b689cc660a896237f090d7b311d9e39aa1eee5a4e3af00843c965c30ca9aa5dd7767809d27d4f66777661779d2a1fb90b014329a1973e67b8989de924e8ac98673667e4f734382f87f0dd0300d360142afa772d5beca2ef248e90a7bd32240c4a5b5f41aed3f4b63f90642f138186fe17afd713a3242eea7b2dd0f32b06b67681", n: "af823063550d6e5adcca01a1ae1fe357f73d7e5c60cfa25e4beac24304b70623654fd13547de869899be532f45f3c5ff26b50292dccd112dda1478721c05304445058499bd00f6b104e16fcf2d0af55781be147787227eff54a25dca42b9d6f1fc8f4b821c099f483c402addd178330167aa9b1021dae121bb2bdcb0127ac47ae866a1579f2399c70e69293ddd3b0bacec2df9dc518aa0c58c2d7561c5783ac32e57b91d16d6c57764755894963733b85f19f9a3bcbf624199cdd1b31cbecc5448b132c3799e2d0e569f0ba61245796db5876820ef125f4a230039c5cd16b2414855bf3a3b565f81787a4e9b264c9bc855b4fe7ac17caca1bc5f070594a9c175", e: "010001" },
    SlaKey { name: "MTK_B3G", vendor: "Alcatel", da_codes: &[], provenance: Provenance::Codename, d: "12ff6a160cda225ddc898cc6ef7dd3c69d05dc24d23b7a0334568dc85191f3b63d278ab1c8449507dea8533496e04c77225a12a27b7abcf34d10c3cd67b1b41d7c19c44114e344a74396541d998d7b76ca06d0322bf3333684652528df22021c190bc38acdac2a3be6e2d0bce7f1e3c77a71750ff17895cff9c6225275a3ce81", n: "cf8243d13128ed39fadad9ca97c15585d634f4d9b38dd59e4eec4b0b93e4eb2fd2d96c425855e69706d5c11021a8c2e08bff87b424bed2dc3efa9360bf1bcf80c96cd4ba9c39eb79bfa2bf9d4efc5a56798ccd9c6599ede595aea644086605fbe55b2f7719fccbafe0c95956fcffb0ce77a9637c9ed66e067165cbe901eb041b", e: "010001" },
    SlaKey { name: "MTK_E8", vendor: "Alcatel", da_codes: &[], provenance: Provenance::Codename, d: "95b32d61a10e6c2a54fa4e5e020d590f6bf0f295fa87fa03b3d00dcdc4982dc997ad5c7ff872255141ec1b77f714c14587ffb87c985531c937b245062ee03514aa796ad79698c40c49a8b3c54ec66fc20deb874a8bbce87239c414f541367a350d525fa6bdea77e4cd3078cf7ddf22a8aefb0c595a6c76285d837008c0a77e29", n: "bdef438901dfa726cfc2cca59d12f009108b8e1fd7dd9b91a5cc71fa7b1e36c8783f9de5850050e6505fc715c50bddd59a3064b05214c4365360cb98d080cc38658a94695184b564e8e8dcc28f70eb0122a4bb7662e3a1f34c057ea523819ed02ed46bae0cd9530b0536cbe7a1ba3f33a45feb2f92ff5104dc32ebe94f249eed", e: "010001" },
    SlaKey { name: "MTK_C3G", vendor: "Alcatel", da_codes: &[], provenance: Provenance::Codename, d: "4375be875664fad432cb6476f1c7aeecaea3166a51eadeaa32e96d0d79dd159b6287f4cd42685330fc15391eb4ee83dc6fd22a913c5fd5023d8fd6b71af8b530209b5355acf1cc6e6397aa6e5d2dc92b7d37635d391cd22a3aa337d8fc0a274cdd7d6630395d13517e32c91daab2f5378ed7a1be86c81c2e775c249201f2c221", n: "c04e6a1be49c5a57accaebc837099b40890180fc046c3dca58745749d0979cadb63b8b4573fafc129c2f89ebb64c4ec81339e862f5638ae145e2c8bc291097e6b90434ff3f3a1e620fa77dcb6d963f53b79abaf4eefb8a5d4378cdf4ab3060a9901909fd455cf850ae5adbdf035cb3cbcf572ac4dce4bc1321562273a461ddf1", e: "010001" },
    SlaKey { name: "MTK_K6", vendor: "Alcatel", da_codes: &[], provenance: Provenance::Codename, d: "4f65cda0c3ac66753c58d748db46bfb8cb8dbd1f849c7444afcf37dc6bb218904c5a2fe08808680d2a6e7587681256a6ed9751046fa42ce44874bf2061f40dca4953c345c2f156e8ee7e2f497ebc59b3ddccda98584dfc999d213d6782f2b0faff59a9671cee801defeb5a51178a7b95c487aa735b463e8b1321b6ebe58c7401", n: "a7e3089840bb7a9a7a972e8c88d7c464fe40dc4771a2df0da981079cc800f5d3cd45ed9eb34efac6bf7d2aa6dbc1266285f50d7e86e6e0e5dc6d062bc8fe871672139904e5ffe64c6ffb4ff00817ffc0ad4c18787a253ba5f7f7bd8412e5f46e2c264cedf174ed5163943331a658b434c59ec9e11b269e829ab638c80c4ebe51", e: "010001" },
    SlaKey { name: "OPK_VLE5", vendor: "Alcatel", da_codes: &[], provenance: Provenance::Codename, d: "4befe0eb0c424d83cd2dacb59740cddec599ab3c8833dee354717425993d12ba5441056297153bb3d2667c3e9c76caabc349a07cfab60efa9e5e7b35e971fe7eedac090a1a5a7d8a2cd59de84762f09cacffecb65bf70ed504243721fd0e094c3f216fbb85778ad82829658232a2f472919e992060394e79f2aada9e8a42ce21", n: "cb676a5de86e2c7d75a17f10fb2e3f81a473e5d2d088833d8c1928ce78caf1000aaa607c83f55b57dc07fac7a9ecad1600df5d033986c02c003884620661a9674042a835b99cf8a024c27a10410eb379ac69e72d6f5a9cf72c185262331c98879cbc225de835d864983d2bd085f1df99341d3cbb0ba3b0a50491c8ee98d691b5", e: "010001" },
    SlaKey { name: "OPK_U7_1", vendor: "Alcatel", da_codes: &[], provenance: Provenance::Codename, d: "18e2fa361f4e7fc86574d9a93f2113a4d99d272710f303e29e07ebf71444335ce789dbf9816d472b27935ad49202379e44023071706bd0058e2bae45ace0938e75610579240ec87086d27fc0844ba25bba09214ae43037cb902801a58915ce58c6f805fb3ad6cf7996f25e0cf0a94c13e04eb4370ed6b93c39ba2136f8cfd101", n: "de15dc10818e30c363bd0a87d5f8d89b832329fa25b8388709d94e9b0ee4efdd3e24eed3d931f01ea1b0e2b76265d7dc270ea8012545bb7245c286761210bf46c6dd1fadefc257fabebba29bbbd86e8336460e5d21888a319156e8ba529e4b6a200136ae4aba447fb37a357028142d8b16d79a421d513ecd9b9ec0d908ba8217", e: "010001" },
    SlaKey { name: "MPK_U7_1", vendor: "Alcatel", da_codes: &[], provenance: Provenance::Codename, d: "88a4477997b57337cb144d0656bd2d5f0ef59d6b574b631a79ac8015a4c20d454e1df85682ad25eccc7fb92be373259fffe58741b5a85e50caa68b9fe84f6e295d2176b96c20ff819e8bb889702c474effe1a77710ff3b93e896fa488f1717c75e46a1b0f5898fcacfa35943f1abf80ebb665ba7fde59c4baa61dd2f6c5ec001", n: "b6a33b825b0cf6abd3c9d39d1c8bdce50a41f9bd5ca2de52c4c447afa9943f5c1365d2e9cb7961ffd877fd38696b4479a8bb7eb8da15bd8d59a1cd7e5ee517d1a20f29bc66974f87796a11f7537529f8f46ac57861484808bfce9ee6cd6527f7fe3bfd57b4a7fd46f8dc047d6c8370de6507620c2b9a3bf864e8ee4c4d2abda1", e: "010001" },
    SlaKey { name: "MTK_S_AT_META", vendor: "Alcatel", da_codes: &[], provenance: Provenance::Codename, d: "8294e45929b8f95a380c59fe715da5225fd518920a85fdc9a8b2ade6675b7680293c21539fa4466907cb3601b072d8adebb0481ecf069baaee00d0f5cb4396f4ffea11dfd41f3c62fdeb312ee9b4be2026bc40aacd9ff928130fa7af0305228dd5e47c551c2a701653dd6841b9566099de99e2731194ae617ca8d9df99a47c49d9f514620ea1e3742da8dc7dec6756403631a274dc226c6121863e4a571a120b63c38d134853df5b986fac1565e1f3bd8a02d239462967e9c71cedd9ae0c0eec330018ca553cc7cc2fbc73d6ba37be2fe360644ff69ab7c734264675c057417857df4ca206dfdac9a5621f9d8e45dd2e58dc8b4198667de3efd1d5bd7ce007a1", n: "d1eee63f19d148c904076c507aa8d4f6c7e931a65476fe5231c06036fea2ecbcb8c811882c4f70e6e3523be73f5c7a83570f3a40bd894399a5ee9f903e8e745ec4e4e034495175b167192535843f06241d6477e3ce1ad5270e590db9cb905404c01aa407433fa2c2ca1f8366c1623fa45bd5ee68e3145a57f9af3e6e68fce41b8c682c0e07f3c48f4b377951b23b467fea0d4ee0e67c0235d0e83ae27e40ad1c060063ceb966835a0ac1eb68066f8b55775ceb7b444ffaeec19548a42247ebe687f881a0c8e5277beec22241e2ddae1c21cec8046eb005302812b7ef42ac153cab317bbeaad73f7ccaced38c433530b7e0ad464150026025a9a3ff5d45e025db", e: "010001" },
    SlaKey { name: "MTK_B7", vendor: "Alcatel", da_codes: &[], provenance: Provenance::Codename, d: "776b1deb8c3e943b3dae67cf2b597ba55c439dc1fa10e4e9ea530df96bd0815cc3ec3ef0267f89a699c5cb64bdb91e5e9ae4c7af03cbcfbfb4755cda55e3a31d510f96a102b5aed90731788a426e371f8ae24f660403377cc0836a06b2a8e159bd177f4cf68e36d447e4b52ca63611cd8416c1efcac52143106c272f7474387d", n: "e3e3166f47177de4915e915a9d555d980afad96be22cbb8a02516ac8fe69657bd10bc6d072046dcd33e4476e24f128cb7ac613df140cefe71abf080a74d27c114635d3954c55299f6f81c2a0aa14c4c678307f4b3bbf0c64f0006051ea7573b5b0cc290201c76c4d272c981b1bb19bd0a0a0ac046e6e63b0f4cf88d2c98a5c91", e: "010001" },
    SlaKey { name: "MTK_BACHATA", vendor: "Alcatel", da_codes: &[], provenance: Provenance::Codename, d: "9fe029a23ff7e37c749386fcc9a640450546b95e5127489d364d380393c99f5c10da6d7cf0ed955f4a5f3d8d90d97cc7c49069d394206f9b59c11568ffe66163eae377447abb103cd5d4256885cf7984b28cff8a096dc479b9196d66cd534cbdfece7a61de04110bb14a3ba5e0f20ae0bb4d82e18fbff0335904dc09b829e91", n: "94cc529bb1af0ab8043f09e3ca612d787cc19485d3769546e750f6edb844979ba8f1f9afb8b93b521330b74713831a78a584f7b24780f92dd00e5d56ce8defa3cd39d01752e514a4c2ba7499f334729622049491b1aecee6c9e1c867e996c294b10f5d62ea4504e333424b280162087296c300c01fdf75f47d874df40dbdb94f", e: "010001" },
    SlaKey { name: "MPK_VLE5", vendor: "Alcatel", da_codes: &[], provenance: Provenance::Codename, d: "7005d1bf5be81db7b17c9b16b1d407b308b42e3490e75a93e9d00fd6c812d1d8db2f1041a342964808a037f315a448ecaf0502a5215c58f0de709c5bd87e3a65e0291a1a23547c76cf437ef1d9b434b70dbb417049a31de9ee7becf218a5bb63b05fb84ff49d1e6aaa4b9b4376f47417435ecd85ccda63be9070e7892ecd4a41", n: "a62bf756a70657b6b560588e85e662e181b6a61ae466ac3d0d2e971f160e88216792cedfb1979b3d6b665068eee8a8699888cd74ec9482c61ae7eae3571e50beccdcb336477c26040d09b46dbd93efc0fece4adde2e00c1cbedafd6ad7c43bd621675a6a46425c5cf6182fc5602be443a372fb4ead4531e64285ce29be913285", e: "010001" },
    SlaKey { name: "MTK_C7", vendor: "Alcatel", da_codes: &[], provenance: Provenance::Codename, d: "31d28ed040a8ace0d56fc94b4a7d29dbb135d62c7905621818d657499fd6ff6fe7417592cececdd3f3d37ec0a361228da34d3e7a2724b7832ced00008fb4ae500357fc3d285c64fbf7efd4bd1ee48ed40190296171acc3c2d0c69e89da5a8fde7e0ba7048aec6bef1bb19646f883fe9d77d8d263545e7c00e8604be38210d065", n: "c1d6c392828f4620e455c138840ab448cfcd4aca821663335dba9c51dec9b8198301ca6b069adefcd1887f1cec31c15674ab264daeeb82398b419f08b4236904203c48a7db8724f1773d04a6b8c88cb38907a00bc53e86cdb2bbf479a68b8241382bdc5ac6105270efc2da4cb91a36459ccf6a2a87dd56ec4c331dd419ba5931", e: "010001" },
    SlaKey { name: "MTK_MARTELL", vendor: "Alcatel", da_codes: &[], provenance: Provenance::Codename, d: "985e549fd42c0b4955d3db8c3ee601f65e10a3db08f957fab4016dbad0f60c7e09e8b7a782404cb0fc7c805dfd67fed814765ed58b7a146ed2c1d31b80e3f845a45b6ccda5a0344247be404c23debf027c7b5082373372b49bf78d9058caa66c57d3be829088c3610034faf1ea9f24a21110bbb3865182747ca1779e83c6983c189b3f19f3df49e5f9cdfa57f4f69dfae53e19ee0b1ec30986d59ad11f52bdc022a9499dfa89f8546d266f6026aa307501ca5a619f5413a45ef38f139c3ea8b52f02fbc8983aa878052d9108668ecfc8605057a298355d2f680c34630e224c57dd4c4f2dc0d51766ef7070daddfa3c885a3f94d76c943c6c1054d338e2323b99", n: "a800d061e4a42e4c3453a17cc8daa974e23bfaa403b4a60fad6d3516d8ec035c1ebabdcd60009d9b8c639954e616c6cb6cf821e31e58772ffc366e6ffb7314657567b12279a34dd69e46b8a4a628dc2dfabc68fa1d89388d2058a97d2e31520b4fb04bc2f963e110e8541eefd22d90a03eca806b3c6a20c6bd1a7468e61ea1ab283ed1bc462dfae189eb5fb451f802fb868cda9a7409aa52e42b18882e79f4f1c2377829fafd9760468bd1db823bd9080378cf46ef405d91636cafc03acad9fada6b0446dbaf51e9d533887e4a3a8f62114063e0b8920684c28bfbe256aab26e98751166358c201347ba6c3b36d49aab6302fc248eea3c254e15a08429fd2149", e: "010001" },
    SlaKey { name: "OPK_U7", vendor: "Alcatel", da_codes: &[], provenance: Provenance::Codename, d: "61ed86791440c26491b763730f483c18c32fcd77bdb6f9e9e3e11cdfb9716d22c392c68556219e2b6c1ada57649ce2de559c239a9ff8f33252480421e4a2649df8e3ee0095c9bec361f25a5ec67d0b4d96c73404ff8a115fecf1173a6568845480fd4423b5dba2e5111335655f3bc2f3fec65510648571992e010ba0aaf243e1", n: "9f94e8f1171fed4b427629c928e807b2220f109ac70a3d5b1b8cbd295bc3fa3226d3903298cd81319b9b08a6f8e77efad0b04139b686ee0d1586175913ad6f65d6cf21bbc7f769885381ba6d840414b26fe7b9b3e393acacb3453e3a0cb79ca21cb38a42685a03462244fdb2a5f1d8b9e20745fb3206e799655c47146310911b", e: "010001" },
    SlaKey { name: "MTK_S_2020", vendor: "Alcatel", da_codes: &[], provenance: Provenance::Codename, d: "b86887499d157d3b1feb1041b9d2e94065732b41d22feebce317676321d66d1babcc7a53544e35a714c207811e62d134291d616417295e5b0c4aa3d65e40b41a352822263c22cbb4041a1883c76b97a8c925cb428a7b2300622ddaec62209d8dc0c60159f6c7ccfc26768bc469deec22bcd62f49f4c2ca1b2cf0be49d6e5ec563279cdee79c92800c6c965200d316c79285551a54359b37ec4173eadf4c0506d857ddca4831ade7ea8f13097b4e2b630a2d3eb9c57abcc65f84d693c55e361763d8d37bb40cd6e2520684ae05edc62a36cda6747509600f4605b7ed924ee1ad49e66eca1176a20794600173dbb42fced2f1fa0cccc0af3b56d58453bee420099", n: "e4cc4967bec817bb348468024c3084b15fd4f7810c8a9d078a4f51cf9974d2e3bae8d5a19a85c0a73befd0675100e642a3f425e3192dfb1de56928c37f45fc142adaa65798ada863b84d4b5f22c3f79b95cc201ac7c292c99475453a62b7b7e06e84833dfca7a0df931084932a80129e543c6d24a13c5f2cba6ef5ffed9efd4dbc20496f5194f0d1aad9d789f32577f8846df9a14778504ccb5dd7507114c148c1937fb99da15f9596d4fa052cdaf1f66d7e5e0c0793628752bf9af3c4ac67e21c21d170ad448160761bddf586a4900fbb7dcc44467f1550d15db774d7cacfe3105b465321a5f95fec22c2011d616a5c0e22f0535dd1f969202be56ec015f891", e: "010001" },
    SlaKey { name: "MTK_U82", vendor: "Alcatel", da_codes: &[], provenance: Provenance::Codename, d: "3f5d99a61561d70c6c335a30d9a11fa8a3ad70fbecf46c9e233d57aa827cccbb137c060a47e693e234ba1b532851053e17446d5582b9fee205c0d12c7613378c8b8c8c0184cdba90d56a308014aac0458c5572699d599a15ba36146b6f2e230034708cf67d31ab837b7bd8e5967fd9a7bf413b7d9314302b18e48962d01cf6f1", n: "ed2055a7b95db86f7e3101196ae6218015d70d03df6fd5787de150e82927443097a90485757743447e2f4641afcf510acf585f73e79c45b2908d5de8835221a76d93e48ca465ffbe0dd76cdaa98550ab2e7b84a6470d48595742fb54a204442ce67bab989c69adf86457e313eb24c87d80aa7d635449fab0d97b6b08c5f7c86f", e: "010001" },
    SlaKey { name: "MTK_JADE", vendor: "Alcatel", da_codes: &[], provenance: Provenance::Codename, d: "69fd6b9e25ba604e204ec90e8e0769b28417e6b52dda7ac53deb712c549f398a48ea8ad20bf065a093ac85f336f92f1221d3413f3793bc8c7c6057a091828c04f6fb695f43747d0d22de100bccce70ac7a8f9d092afaa7d44fcda99b12454f8c887e383c69e7e21ad15203eaae51d803cf35da09c8d536139c658bebfddccf01", n: "e8490dcbd3488278442f78ec5634ccdb8befee081ed0d19071480a10c299416ab8d0e9eb19e8975cac260606463c51bb62875ab24690d07905b9c48fe60086da12899bce3dbed91e0157cff76f27a1c09b37e837e7acb71da3c0e30564223ae20216fbcb3de5e93c2d7f98827d61441b988e57497c1ddacb87cec1e73139bf67", e: "010001" },
    SlaKey { name: "MTK_B82", vendor: "Alcatel", da_codes: &[], provenance: Provenance::Codename, d: "88a4477997b57337cb144d0656bd2d5f0ef59d6b574b631a79ac8015a4c20d454e1df85682ad25eccc7fb92be373259fffe58741b5a85e50caa68b9fe84f6e295d2176b96c20ff819e8bb889702c474effe1a77710ff3b93e896fa488f1717c75e46a1b0f5898fcacfa35943f1abf80ebb665ba7fde59c4baa61dd2f6c5ec001", n: "b6a33b825b0cf6abd3c9d39d1c8bdce50a41f9bd5ca2de52c4c447afa9943f5c1365d2e9cb7961ffd877fd38696b4479a8bb7eb8da15bd8d59a1cd7e5ee517d1a20f29bc66974f87796a11f7537529f8f46ac57861484808bfce9ee6cd6527f7fe3bfd57b4a7fd46f8dc047d6c8370de6507620c2b9a3bf864e8ee4c4d2abda1", e: "010001" },
    SlaKey { name: "MTK_S_2021", vendor: "Alcatel", da_codes: &[], provenance: Provenance::Codename, d: "cf553c03ac3cf21fdb4097d4a97f35fc6c305a2e30dfbebb7667ba2adfdec99d3277bccd314281c592ade680b42849fde6122659a68cd7e525b764520d612c7c6c141bc4b2594bc88732d4ca0a97e464d7c1ecf4fc2788f1920cb030c1b2b3ea84e8d6191d5e53d56c5fc495051a1d0fdbea947d58a9d773a68152d157d4bf57f2b4fba8182f96ea4c9b798018361054f95b251089c786be542c7881c49b077ad52af25a359bb26257170706217f66533cf4b8379a1fb7a30c955c8ed4c1c6dca905ce6e7e5e92ec7e1bda1db44cd187a9e5137fe44a37cfdbee173a49654994926cb2fdd7857dfc8978d9de73e899e18f5dfe33a64e6414fc5d93738f8c5591", n: "df85f4c4ae8c98e78142d403d002276a5bf9edd17870caa848fc45720e8b4be94f6f9a47181417840a5b7d4fc36575129afd6a848a0de3f62fac5b5f687a2219cab8cdf2e7527d6af3c6be84eb99bf519b0b210960fc8f5223c9bc38e8f20d0267642153cf370312b955143e10490c6a207868ac7ac314bbe10f6063a1ba606e28d248a1ee3e7000d12e9c4ebd47ae483b625156b82026fcfdc36118198cac1463aeb56bdfe260efa38ac1d4123c13fe59e0fb0f2f895609c117f7a39fb9f27c356d4748cf7af41e15ea68c6c7c64c4d0a1acb4632965e0260d9b08de9fd81b82050c9929b79ee865f89272483b6fed8a409d6a1af2429d24fd358a4b4da4e77", e: "010001" },
    SlaKey { name: "MTK_MINIQ2", vendor: "Alcatel", da_codes: &[], provenance: Provenance::Codename, d: "a475ba952a9f2f9e58d6ec91b41a03158354ea1e451656d83d15691c07eca3410e7a2401283462f66a0ebf1f91682a80ae61168b2260f4368f93e197a9db65f4139523ef5449a6fa77568a9ffe90e0a34a37f99b7c1ec6ed1683a574d9045993679ef73299991cd43b96fdba6673ae4318f2f635a816f8559d325f9ebe428a01", n: "ba1d10a245e60471e8d3138611615170f213cae5b895c8af35eb720e2671915f07dd6ccb5384d7580200d18f430c89405dcb0be6a5e91cff0fda970e292d5f0704720473bc61e19590539b1bb08ce2b306755db1f70cf1193933802ca44281fe01699f75e56fb7660fce0342ccc284d497a17ad7d3d15eaa20ad4c67bd92de61", e: "010001" },
    SlaKey { name: "MTK_HIGHWAY", vendor: "Alcatel", da_codes: &[], provenance: Provenance::Codename, d: "5407571c851f5b877a2255c6887c5d832369698b481c81db8ac07062dfabc7229d4b00f95956665743f7deeedbf54a17c9a404c97433f46d983bd0c5f49fa4b013b9d86e5f1377f563d8299675c0ea2b81f51c33ad74a265184df9389eefb8e72d2f0585e4a41826b8846b0ee6da5ef8cce471536109fe4c658735247ebbc301", n: "beca753fd31ef104bbb01b0a7c560c7bc040d30ea18f216b64b7de416b695af2b3350ecc02fa5224b412793f876a7bdbd8cbe7fecd754aa8214a27bfe7ececd8caa16959df83bdaeed524880a820f8dfe601dc70f164ff1921baaa06efd8c584c22269a109d16287356fd30e7eb02a1365ca93fcb8088278f119a2c7298306a9", e: "010001" },
    SlaKey { name: "G13", vendor: "Motorola", da_codes: &[], provenance: Provenance::Codename, d: "aeac47cd11a5dd6c5eeec43d8f2c536a2917cef95ad02f5a7c978e88c35702b590f7a72a2af28aeb9b5f5b2d8056d03f916595d189c9b6927ac0874980537178aace8e1831dd654e0b72ff2f44670196a57a43c340355caf828b331a5715aed4e06d5d18896bcf25b201a0dc9760b0b2ef1cfb4eab6940d7f8e2ebd86dc1e678aa69f6b0bbf55c688bf72c2123cf42e367f789e2592ce281c7c4752e14f6fd00d54610977def753e3890f12f704688537e860d81142805750b805e7cae3aacde1cd7a272d227e9f8ccaadcb4d06489664627bac46caf5da0f0740ceedebc7ed1c1d1eb1e37c6a8a9e6a0454f742b3248448b20c93d5ff6e5c789907a862c90a1", n: "da61964924f441559a1f8b5264ceb01dace8e417413bba4657f4556811d07b85074fd6987f315a7492e003d03c57fc83d3b889f2d4f136d0989e515a08628a7b16a300217162dc35c340b1127046aa86649b763af97f7c9871964483de6695cda2e8cce82e1f6a0f701af8be767bb16927489524f8fc9a2c280f5692e850e4c4e2606436cf2e253147afab32e6b92a19fa180c43cf480619b71b3d6a7863c7cc376c0a36bcf8ba3da89cbf3e6daa4691dcd769c0ae4535e502a9966aff3f123c7a0eda2df04593b0e1fc60dc688f2ba7617dfe67d31854443ed95d2645323728c594ca49daa9351a572e3182d0a1b3146c92cef87380cbd2deffebc4e8f420d3", e: "010001" },
];

impl SlaKey {
    /// Modulus size in bits (derived from `n`; keys are 1024- or 2048-bit).
    pub fn bits(&self) -> usize {
        self.n.len() * 4
    }

    /// SHA-256 over `name:d:n`, so a silently swapped or edited key is visible
    /// without printing the key itself.
    pub fn fingerprint(&self) -> String {
        sha256_bytes(format!("{}:{}:{}", self.name, self.d, self.n).as_bytes())
    }
}

/// Stable identity of the whole corpus: SHA-256 over every `name:d:n` line.
/// Pinned in a unit test so the bundled key material cannot change unnoticed.
pub fn corpus_fingerprint() -> String {
    let mut buf = String::new();
    for key in BROM_SLA_KEYS {
        buf.push_str(key.name);
        buf.push(':');
        buf.push_str(key.d);
        buf.push(':');
        buf.push_str(key.n);
        buf.push('\n');
    }
    sha256_bytes(buf.as_bytes())
}

/// `MTK_SLA_KEY_POLICY=sourced` (also `artifact` / `strict`) restricts SLA to
/// artifact-sourced keys. Anything else — including unset — uses all keys.
pub fn sourced_only_requested() -> bool {
    matches!(
        std::env::var("MTK_SLA_KEY_POLICY").ok().as_deref(),
        Some("sourced" | "artifact" | "strict")
    )
}

/// Keys to try, honouring the policy. Kept pure so the policy is testable
/// without mutating the process environment.
pub fn keys_for_policy(sourced_only: bool) -> Vec<&'static SlaKey> {
    BROM_SLA_KEYS
        .iter()
        .filter(|key| !sourced_only || key.provenance == Provenance::Artifact)
        .collect()
}

/// The keys `handle_sla` should try, per the current policy.
pub fn active_keys() -> Vec<&'static SlaKey> {
    keys_for_policy(sourced_only_requested())
}

/// `mtk-sla-keys` — inventory of the bundled corpus for auditing.
pub fn inventory_json() -> String {
    let keys: Vec<_> = BROM_SLA_KEYS
        .iter()
        .map(|key| {
            json!({
                "name": key.name,
                "vendor": key.vendor,
                "da_codes": key.da_codes.iter().map(|c| format!("0x{c:04x}")).collect::<Vec<_>>(),
                "provenance": key.provenance.as_str(),
                "bits": key.bits(),
                "fingerprint": key.fingerprint(),
            })
        })
        .collect();
    let artifacts = BROM_SLA_KEYS
        .iter()
        .filter(|k| k.provenance == Provenance::Artifact)
        .count();
    json!({
        "source": "bkerler/mtkclient mtkclient/Library/Auth/sla_keys.py (GPLv3)",
        "count": BROM_SLA_KEYS.len(),
        "artifact": artifacts,
        "codename": BROM_SLA_KEYS.len() - artifacts,
        "policy": if sourced_only_requested() { "sourced" } else { "all" },
        "corpus_fingerprint": corpus_fingerprint(),
        "keys": keys,
    })
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn corpus_fingerprint_is_pinned() {
        // Changing any key value or name (or adding/removing a key) changes
        // this hash: the corpus is bundled vendor data and must not drift
        // silently. Update the constant only with a documented audit.
        assert_eq!(
            corpus_fingerprint(),
            "b8aadf41dcee51e1f6c39384df2bd80868ab53a1bdf334998a8f58ec452a5010"
        );
    }

    #[test]
    fn every_key_carries_provenance_metadata() {
        let mut names = HashSet::new();
        for key in BROM_SLA_KEYS {
            assert!(!key.name.is_empty());
            assert!(names.insert(key.name), "duplicate key name {}", key.name);
            assert!(!key.vendor.is_empty(), "{}: missing vendor", key.name);
            assert!(key.bits() == 1024 || key.bits() == 2048, "{}: {} bits", key.name, key.bits());
            assert_eq!(key.e, "010001");
        }
        assert_eq!(BROM_SLA_KEYS.len(), 36);
    }

    #[test]
    fn artifact_and_codename_split_is_exact() {
        let artifacts: Vec<&str> = BROM_SLA_KEYS
            .iter()
            .filter(|k| k.provenance == Provenance::Artifact)
            .map(|k| k.name)
            .collect();
        assert_eq!(
            artifacts,
            [
                "IMG_AUTH_KEY.ini",
                "ROWAN / 0_2048_key.pem / CHIP_TEST_KEY.ini / lk/files/pbp/keys/toolauth/sla_prvk.pem",
                "SetRsaKey in libsla_challenge.so, secure_chip_tools/keys/toolauth/sla_prvk.pem V5",
                "bootloader/preloader/platform/mt6781/flash/custom/oemkey.h V6",
            ]
        );
        // Only the two 6577 keys declare a DA code.
        let coded: Vec<(&str, &[u32])> = BROM_SLA_KEYS
            .iter()
            .filter(|k| !k.da_codes.is_empty())
            .map(|k| (k.name, k.da_codes))
            .collect();
        assert_eq!(
            coded,
            [
                ("MTK_6577_HUIZHOU", &[0x6577u32][..]),
                ("MTK_6577_SHENZHEN", &[0x6577u32][..]),
            ]
        );
    }

    #[test]
    fn policy_filter_only_narrows() {
        let all = keys_for_policy(false);
        let sourced = keys_for_policy(true);
        assert_eq!(all.len(), BROM_SLA_KEYS.len());
        assert_eq!(sourced.len(), 4);
        assert!(sourced.iter().all(|k| k.provenance == Provenance::Artifact));
        // The generic key stays first so the common case is unchanged.
        assert_eq!(sourced[0].name, "IMG_AUTH_KEY.ini");
    }

    #[test]
    fn inventory_reports_the_corpus() {
        let parsed: serde_json::Value =
            serde_json::from_str(&inventory_json()).expect("inventory json");
        assert_eq!(parsed["count"], 36);
        assert_eq!(parsed["artifact"], 4);
        assert_eq!(parsed["codename"], 32);
        assert_eq!(parsed["keys"].as_array().map(|a| a.len()), Some(36));
        assert!(parsed["keys"][0]["fingerprint"].as_str().unwrap().len() == 64);
    }
}
