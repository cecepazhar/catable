# CATable Finishing — Handoff Note

**Tanggal:** 2026-12-02 | **Branch:** `finish/sale-ready` | **HEAD:** `c0eae53`
**Status:** FASE 0 SELESAI (baseline). BERHENTI di batas fase karena *stop condition* (Hard Rule 4 + "Pro server contract unknown").

## Yang Sudah Dibuktikan (Phase 0)

| # | Perintah | Exit | Hasil |
|---|---------|------|-------|
| 1 | `cargo fmt --check` | (diff) | **GAGAL** — diff di `commands.rs` (import ordering + signature `list_connections`), dst |
| 2 | `cargo clippy --workspace --all-targets -- -D warnings` | **101** | **GAGAL** — 26 error di `catable-core` |
| 2b | `cargo clippy` (non-strict) | 0 | 26 warning (collapsible_if, is_some_and, unused import `DeviceLimit` di `commands.rs:9`, dst) |
| 3 | `cargo test -p catable-core` | **0** | ✅ 110 passed, 0 failed (132s) |
| 4 | `cargo test -p catable-app` | **0** | ⚠️ 0 test (lib + main tidak punya unit test) |
| 5 | `cd frontend && npm run check` | 1 | **10 error + 34 warning** (prompt bilang 11 — realita 10) |
| 6 | `cd frontend && npm test` | 0 | ✅ 86 passed (15 files) |
| 7 | `cd frontend && npm run build` | 0 | ✅ PASS → `build/` (adapter-static) |
| 8 | `dev/verify-audit-fix.sh --it` | — | Podman ada; `db-postgres` + `db-mysql` running; butuh `docker` alias (hanya podman + podman-compose) |

### 10 Error svelte-check (file:line)
1. `src/routes/+layout.svelte:797` — `onOpenAbout` tidak ada di `$$ComponentProps` (ProfileMenu)
2. `src/routes/groups/+page.svelte:10` — `export interface` di luar `<script context="module">`
3–10. `src/routes/settings/+page.svelte:73,74,74,76,76,86,87,87` — `ent` possibly undefined + `ent.tier`/`ent.expiresAt` tidak ada di type `Entitlement` (union narrowing gagal di state `none`)

### 26 Clippy warning (ringkas)
- `license_local.rs:58` — `map_or(false, ...)` → `is_some_and`
- `pro.rs:949` — collapsible `if`
- `commands.rs:9` — unused import `DeviceLimit`
- (23 lainnya: if-let collapsible, match simplifikasi, dst)

## Yang Belum / Tersisa
- `dev/verify-audit-fix.sh --it` belum di-*execute* (butuh `docker` alias atau konversi ke podman-compose; DB sudah running)
- IT test (`cargo test -p catable-core --features it`) belum di-*run*

## Perlu Keputusan Owner (BLOCKING — stop condition)
**Phase 1 item 2:** `DEFAULT_API_BASE` di `catable-core/src/pro.rs` = `https://gcc.fathforce.com/api/caterm/pro/v1` (path CATerm).
Pertanyaan (tidak dijawab dalam 60 menit):
> Apakah server GCC sudah menyediakan route khusus `catable`, atau CATable sharing dengan path CATerm (`/api/caterm/pro/v1`) yang sudah jalan?

Pilihan:
- A) `CATable pakai /api/caterm/pro/v1` (CATerm path, sudah jalan)
- B) `CATable pakai /api/catable/pro/v1` (path baru, perlu dibuat di GCC)
- C) `Biarkan, hanya overridable via env untuk testing`

**Rekomendasi:** A (sesuai temuan audit CATerm — core API `/api/v1/licenses/*` sudah jalan; tapi perlu cek apakah catermpro path yang dipakai catable juga aktif). Jangan lanjut Fase 1 item 2 sampai owner menjawab.

## Exact Next Command (setelah owner jawab)
```
# Lanjut Fase 1, item 1 dulu (pubkey build-time) — tidak bergantung jawaban:
cd /home/cecepazhar/Product/catable
grep -n "option_env\|CATERM_PRO_LICENSE_PUBKEY\|CATABLE_PRO_LICENSE_PUBKEY" crates/catable-core/src/pro.rs
# Lalu item 2 (API endpoint) tunggu jawaban owner.
```

## Catatan Teknis (untuk konteks build)
- Build DuckDB C++ (`libduckdb-sys`) = bottleneck (6.258 file .cpp, ~10 min per profile). Banyak proses cargo contention melambatkan. Jalankan test satu per satu, jangan paralel.
- `~/.cargo/shared-target` dipakai shared. `OPENSSL_NO_VENDOR=1` untuk build Tauri.
- `catable-app` tidak punya unit test → `cargo test -p catable-app` = 0 test. Pertimbangkan tambah test command layer (Phase 2 item 1).
