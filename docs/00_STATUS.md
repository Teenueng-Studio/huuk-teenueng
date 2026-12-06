# STATUS — content-planner-huuk (Huuk by teenueng)

- Category: Webapp | Priority: **P0-FLAGSHIP** (~90% แล้ว)
- Layout: `app/` = Vue 3 frontend, `server/` = Rust (Axum) backend (ย้ายจาก `apps/production`, `apps/server` 2026-09-27)
- Run: `bun run dev` (รูท) → backend `:8787` + frontend `:5173`
- Docs: `Docs/01_Dev` → `02_Design` → `03_Component` → `04_API` → `05_Tech-Stack` → `06_Business` (อ่านโค้ดจริง 2026-09-27)

## Pilot Readiness Gate (2026-11-13)

- [x] ปิด public registration เป็นค่าเริ่มต้น (`ALLOW_REGISTRATION=false`) และ UI แสดง “Registration is currently closed”
- [x] G1 privilege escalation ผ่าน display name — register/profile rename ปฏิเสธชื่อใน staff directory + มี regression test
- [x] G2 paid plan self-upgrade — `set_plan` ให้เฉพาะ `users.manage` ตั้งแพ็กเกจเสียเงิน; frontend แสดง “ติดต่อทีมงาน”
- [x] G3 workspace data isolation — posts/ideas/hashtags/metrics/txns/content/campaigns ถูก scope ด้วย workspace
- [x] G4 member แก้/ลบ workspace — owner-only พร้อม regression test
- [x] G5 OAuth pick ข้าม workspace — pick ผูกกับ workspace และตรวจสิทธิ์ผู้เรียก
- [x] Pricing copy — ฟีเจอร์ที่ยังไม่มีติดป้าย `Planned` ไม่ขายเป็นฟีเจอร์ปัจจุบัน
- [x] Review Hub MVP — magic link, comments, approve/request changes, expiry/revoke
- [ ] Video timecode proofing / visual diff / white-label PDF — ยังไม่สร้าง
- [x] Plan limits — workspace/member caps ตาม plan (manual activation, ไม่มี payment gateway)
- [x] Facebook Page publishing — backend + Content Studio modal
- [x] Instagram single-image publishing ผ่าน Meta Page ที่ผูกบัญชีธุรกิจ
- [x] Threads text/image publishing + OAuth แยก
- [ ] Real analytics และ social publishing เจ้าอื่น (TikTok/YouTube/LinkedIn) — ยังเป็น partial/mock
- [ ] `MAX_ACCOUNTS=20` — ต้องตัดสินใจว่าจะเพิ่มก่อนรับเอเจนซีหลายรายหรือไม่

## Next 3
1. ต่อ OAuth จริง 1 เจ้า (Meta/Google/TikTok) end-to-end + ตรวจ `/#/profile?oauth`
2. ตรวจ analytics และ social publishing ที่ยังเป็น partial/mock
3. ตรวจ staging และ backup กับ private operations repo

## DoD
Client ล็อกอิน + สร้าง/ส่งบทความผ่าน `/#/studio` ได้บน `huuk.teenueng.com`
