# CATable Phase 2 — invoke() Audit

## Method
1. `grep -rhoP "invoke\(\s*['\"]([^'\"]+)" frontend/src/` → 62 unique invoke calls
2. `grep -A500 "generate_handler" crates/catable-app/src/lib.rs` → 217 registered commands
3. `grep -oP 'pub (async )?fn \w+' crates/catable-app/src/commands.rs` → command definitions

## Result

### PRODUCTION invoke calls (19) → ALL match backend ✅
| Command | Backend | Status |
|---------|---------|--------|
| billing_activate_license | commands.rs | ✓ |
| billing_create_checkout | commands.rs | ✓ |
| billing_request_otp | commands.rs | ✓ |
| billing_sign_out | commands.rs | ✓ |
| billing_verify_otp | commands.rs | ✓ |
| delete_connection | commands.rs | ✓ |
| delete_workspace | commands.rs | ✓ |
| save_connection | commands.rs | ✓ |
| save_workspace | commands.rs | ✓ |
| session_close | commands.rs | ✓ |
| svc_remove | commands.rs | ✓ |
| svc_restart | commands.rs | ✓ |
| svc_reveal_data_dir | commands.rs | ✓ |
| svc_stop | commands.rs | ✓ |
| svc_update | commands.rs | ✓ |
| window_close | tauri-plugin-window-state | ✓ |
| window_maximize | tauri-plugin-window-state | ✓ |
| window_minimize | tauri-plugin-window-state | ✓ |
| window_start_dragging | tauri-plugin-window-state | ✓ |

### MISSING from backend (33) — categorized

**AI routing (18)** — Phase 3 scope (AI Copilot decision):
ai_delete_habit, ai_delete_persona, ai_delete_provider, ai_delete_skill,
ai_dispatch_task, ai_dispatch_task_with_skill, ai_get_habits, ai_get_personas,
ai_get_providers, ai_get_routing_matrix, ai_get_skills, ai_preview_context,
ai_save_persona, ai_save_provider, ai_save_routing_rule, ai_save_skill,
ai_search_habits, ai_toggle_habit_pin

**AI settings (4)** — Phase 3 scope:
clear_ai_api_key, get_ai_settings, save_ai_settings, set_ai_api_key

**Crash/Feedback/Profile/Perf (10)** — No backend implementation:
dismiss_crash_report, get_pending_crash_report, get_performance_prefs,
set_performance_prefs, submit_feedback, save_profile, list_profiles,
delete_note, save_note, verify_pin

→ P2.2 adds stub Tauri commands for production-used ones.

**Notes (3)** — Test-file only (bindings.test.ts):
delete_note, list_notes, save_note
→ No production usage. Dead code in test file.
