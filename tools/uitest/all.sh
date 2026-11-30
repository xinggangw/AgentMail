#!/bin/bash
# AgentMail 全套回归：邮件渲染 + 界面 + 走查截图 + 落地页 + Rust 单测
# 任意一项失败即非 0 退出。
#
#   bash tools/uitest/all.sh              # 跑一轮
#   bash tools/uitest/all.sh --rounds 3   # 连跑三轮，抓偶发问题
set -u
cd "$(dirname "$0")/../.." || exit 1
ROUNDS=1
[ "${1:-}" = "--rounds" ] && ROUNDS="$2"
fail=0
for i in $(seq 1 "$ROUNDS"); do
  echo "════════ 第 $i/$ROUNDS 轮 ════════"
  run() {
    local name="$1"; shift
    local out
    out=$("$@" 2>&1)
    if [ $? -eq 0 ]; then
      echo "  ✓ $name  $(printf '%s' "$out" | grep -E '合计|项，失败|test result' | tail -1)"
    else
      echo "  ✗ $name"
      printf '%s\n' "$out" | tail -20
      fail=1
    fi
  }
  run "邮件渲染" node tools/uitest/sanitize.test.mjs
  run "纯文本正文" node tools/uitest/plainbody.test.mjs
  run "阅读与搜索功能" node tools/uitest/experience.test.mjs
  run "正文加载调度" node tools/uitest/loading.test.mjs
  run "安装版 CSP" node tools/uitest/csp.test.mjs
  run "阅读面板" node tools/uitest/reader.test.mjs
  run "快捷键"   node tools/uitest/keys.test.mjs
  run "界面回归" node tools/uitest/ui.test.mjs
  run "窗口组件" node tools/uitest/window.test.mjs
  run "收发与离线回归" node tools/uitest/reliability.test.mjs
  run "走查截图" node tools/uitest/run.mjs --keep-dark
  run "官网示例邮箱" node tools/uitest/demo.test.mjs
  run "落地页"   node tools/uitest/verify-landing.mjs
  run "Rust 单测" cargo test --workspace --manifest-path src-tauri/Cargo.toml
done
echo
[ $fail -eq 0 ] && echo "全部通过" || echo "存在失败项"
exit $fail
