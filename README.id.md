# Soulsteads ACP

🌐 [English](README.md) · [简体中文](README.zh-CN.md) · [Español](README.es.md) · [Português (Brasil)](README.pt-BR.md) · [日本語](README.ja.md) · [Deutsch](README.de.md) · [Bahasa Indonesia](README.id.md) · [Русский](README.ru.md) · [Français](README.fr.md)

Dokumen ini merupakan terjemahan Bahasa Indonesia dari [README bahasa Inggris](README.md), yang menjadi rujukan utama.

<!-- English source: README.md at 0b54c4ce75f2bae7c5b2d079c17fa5db02a5c6ff (blob d68c4d307fb9fcebd7a06a3c3f1a1fe87e64f2c8). -->

**Integrasikan agen pemrograman yang sudah ada ke aplikasi Rust Anda.**

Soulsteads ACP adalah pustaka klien Rust untuk Agent Client Protocol (ACP). Buat editor, alat terminal, atau alur kerja yang menggunakan agen pemrograman kompatibel yang sudah terpasang, tanpa menulis klien protokol sendiri. Mulai sesi, kirim prompt, dan teruskan progres ke aplikasi Anda. Gunakan agen atau adaptor yang mendukung ACP serta autentikasi model Anda sendiri; tidak diperlukan layanan Soulsteads tambahan, runtime model, atau platform chat.

[Tambahkan SDK yang dirilis](#add-acp-to-your-app) · [Hubungkan dari Rust](#use-it-from-rust) · [Agen yang didukung](docs/HARNESSES.md) · [Contoh opsional untuk pengembang](#try-it)

<a name="add-acp-to-your-app"></a>
## Tambahkan ACP ke aplikasi Anda

[Tambahkan SDK yang dirilis ke proyek Cargo Anda](docs/CLIENT-GUIDE.md#install-the-sdk), lalu konfigurasikan agen kompatibel ACP yang benar-benar akan digunakan aplikasi Anda. Tidak perlu menjalankan contoh terminal atau layanan lain terlebih dahulu. Untuk CLI jaringan yang terpisah, [instal rilis native ACP](docs/RELEASES.md) dan [konfigurasikan klien dan listener](docs/NETWORK.md).

**Kompatibilitas Linux:** Ubuntu x86-64 dan ARM64 lulus uji dasar paket native v0.2.1. Installer suite v0.2.0 lulus pengujian di Arch x86-64; executable Linux v0.2.1 juga menampilkan versinya di Arch. Omarchy diperkirakan berfungsi dengan prasyarat yang sama (glibc 2.39+, Bash, curl, tar, coreutils, dan sertifikat CA), tetapi belum diuji secara terpisah. Perintah suite hanya menginstal CLI ACP opsional pada versi stabil yang dipatok; tidak memulai layanan atau menerbitkan crate.

```bash
curl -fsSL https://raw.githubusercontent.com/soulsteads/soulsteads/main/install.sh | bash -s -- acp
```

<a name="what-you-can-build"></a>
## Yang dapat Anda buat

**Tindakan “Jelaskan proyek ini” di editor.** Jalankan agen pemrograman yang sudah terpasang di proyek yang sedang dibuka dan tampilkan kemajuannya di samping berkas yang dibaca pengguna. Editor tidak perlu membuat pemilih model sendiri atau mengelola proses masuk agen.

**Langkah persiapan rilis yang membuat draf, tetapi tidak menerbitkannya.** Kirim permintaan satu kali untuk merangkum suatu perubahan, kumpulkan teksnya, lalu ajukan draf untuk diperiksa manusia. Alur kerja Anda menentukan apa yang dilakukan terhadap hasil dan apakah permintaan izin diperbolehkan.

**Alat yang bekerja dengan lebih dari satu agen.** Mulai dengan agen pilihan tim, lalu izinkan pengguna lain mengarahkan aplikasi yang sama ke berkas executable kompatibel yang berbeda. Antarmuka aplikasi tetap sama; kemampuan setiap agen masih dapat berbeda.

<a name="use-it-from-rust"></a>
## Gunakan dari Rust

- [Membuka sesi, mengirim prompt, dan mengumpulkan pembaruan](docs/CLIENT-GUIDE.md#use-it-from-rust)
- [Menggunakan agen untuk alur kerja satu kali](docs/WORKFLOW-HOSTS.md)
- [Berbagi agen yang sudah dikonfigurasi melalui koneksi jaringan terautentikasi](docs/NETWORK.md), fitur opsional
- [Menjalankan executable OpenCode yang telah terpasang](docs/NETWORK.md#opencode-native-api) melalui adaptor native opsional

<a name="try-it"></a>
<a name="optional-developer-example"></a>
## Contoh opsional untuk pengembang

Dari salinan lokal repositori, minta agen yang sudah terpasang menjelaskan ruang kerja Anda saat ini:

```sh
cargo run --locked --example ask -- 'Explain the layout of this workspace.' /absolute/path/to/agent [agent-args]
```

Ganti jalur executable dan argumen opsional dengan perintah peluncuran mode ACP yang didukung agen Anda. Contoh ini memakai login shell yang sudah ada dan menolak permintaan izin. Lihat [panduan contoh terminal](docs/CLIENT-GUIDE.md#try-it) dan [perintah peluncuran agen](docs/HARNESSES.md).

<a name="what-it-owns"></a>
Secara bawaan, permintaan izin ditolak. Crate ini merupakan klien protokol, bukan sandbox; jalankan hanya executable yang tepercaya. [Baca cakupan pustaka dan perintah pengujiannya](docs/CLIENT-GUIDE.md#what-it-owns).

*Bagian dari [infrastruktur tim agen Soulsteads](https://github.com/soulsteads/soulsteads); dapat digunakan dalam aplikasi independen.*

[Apache-2.0](LICENSE).

<!-- Soulsteads project concept and direction: Scott Glover (scottgl@gmail.com). -->
