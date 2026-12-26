//! 貼り付け直後の入力欄を Windows UI Automation でそっと見守り、
//! ユーザーが手で直した誤認識の差分を `corrections.jsonl` / `learned.toml` に自動学習する。
//!
//! 非対応アプリ（テキストを取得できないアプリ）やエラー時は何もしない（Fail-Open）。

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use mozu_transcribe::{
    Correction, DEFAULT_PROMOTE_THRESHOLD, extract_correction, record_and_update_learned,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationElement, IUIAutomationTextPattern,
    IUIAutomationValuePattern, UIA_TextPatternId, UIA_ValuePatternId,
};

use crate::insert::Target;

/// 貼り付けがアプリ側の入力欄へ反映されるのを待つ時間。
const INITIAL_DELAY: Duration = Duration::from_millis(350);
/// 編集を監視する間隔。
const POLL_INTERVAL: Duration = Duration::from_millis(600);
/// 最大監視時間。
const MAX_WATCH: Duration = Duration::from_secs(15);
/// 変化が止まってから「手直し完了」とみなす待ち時間。
const SETTLE_DURATION: Duration = Duration::from_millis(2400);
/// テキスト取得の上限文字数（巨大なエディタ全体を読んで重くならないようにする）。
const MAX_READ_CHARS: i32 = 4096;

static GENERATION: AtomicU64 = AtomicU64::new(0);

/// バックグラウンドで手直し監視を始める。前の監視が動いていれば自動で打ち切る。
pub fn spawn(pasted: String, target: Target) {
    if pasted.trim().is_empty() {
        return;
    }
    let generation = GENERATION.fetch_add(1, Ordering::SeqCst) + 1;
    std::thread::spawn(move || watch(generation, pasted, target));
}

fn watch(generation: u64, pasted: String, target: Target) {
    std::thread::sleep(INITIAL_DELAY);
    if GENERATION.load(Ordering::SeqCst) != generation || Target::foreground() != target {
        return;
    }

    let _com = match ComGuard::init() {
        Ok(guard) => guard,
        Err(e) => {
            tracing::debug!("UI Automation 用の COM 初期化に失敗しました: {e}");
            return;
        }
    };
    let uia: IUIAutomation =
        match unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER) } {
            Ok(uia) => uia,
            Err(e) => {
                tracing::debug!("UI Automation を初期化できません: {e}");
                return;
            }
        };

    let Ok(initial_elem) = (unsafe { uia.GetFocusedElement() }) else {
        return;
    };
    let Some(after_paste) = read_element_text(&initial_elem) else {
        return;
    };
    if !after_paste.contains(pasted.trim()) {
        return;
    }

    let started = Instant::now();
    let mut last_changed: Option<(String, Instant)> = None;

    while started.elapsed() < MAX_WATCH {
        std::thread::sleep(POLL_INTERVAL);
        if GENERATION.load(Ordering::SeqCst) != generation {
            return;
        }

        // 別ウィンドウへ移った場合、直前までに手直しがあれば確定する
        if Target::foreground() != target {
            break;
        }

        // 同一ウィンドウ内の別コントロール（検索欄など）へ移った場合も確定して終了
        let Ok(focused) = (unsafe { uia.GetFocusedElement() }) else {
            break;
        };
        if !unsafe { uia.CompareElements(&initial_elem, &focused) }
            .map(|b| b.as_bool())
            .unwrap_or(false)
        {
            break;
        }

        match read_element_text(&focused) {
            Some(current) => {
                if current.trim().is_empty() {
                    // チャット等で Enter 送信されて欄が空になった → 直前の手直しを確定
                    break;
                }
                if current != after_paste {
                    match &mut last_changed {
                        Some((prev, changed_at)) if *prev == current => {
                            if changed_at.elapsed() >= SETTLE_DURATION {
                                break;
                            }
                        }
                        _ => {
                            last_changed = Some((current, Instant::now()));
                        }
                    }
                } else {
                    // 元のテキストへ戻された場合は変換途中や取り消しとみなして破棄
                    last_changed = None;
                }
            }
            None => break,
        }
    }

    let Some((edited, _)) = last_changed else {
        return;
    };
    let Some((from, to)) = extract_correction(&pasted, &after_paste, &edited) else {
        return;
    };

    let fixed = pasted.replacen(&from, &to, 1);
    let app = target.title();
    let entry = Correction::new(from.clone(), to.clone(), pasted, fixed, app);

    let (Ok(corrections_path), Ok(learned_path)) = (
        mozu_config::corrections_path(),
        mozu_config::learned_vocabulary_path(),
    ) else {
        return;
    };

    match record_and_update_learned(
        &corrections_path,
        &learned_path,
        &entry,
        DEFAULT_PROMOTE_THRESHOLD,
    ) {
        Ok(vocab) => {
            tracing::info!(
                "手直しを記録しました（自動学習辞書: 用語 {} 件, 置換 {} 件）",
                vocab.terms.len(),
                vocab.replace.len()
            );
            tracing::debug!("手直し差分: {from} -> {to}");
        }
        Err(e) => {
            tracing::warn!("手直しの記録に失敗しました: {e:#}");
        }
    }
}

fn read_element_text(elem: &IUIAutomationElement) -> Option<String> {
    if let Ok(value_pat) =
        unsafe { elem.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId) }
        && let Ok(bstr) = unsafe { value_pat.CurrentValue() }
    {
        return Some(bstr.to_string());
    }
    if let Ok(text_pat) =
        unsafe { elem.GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId) }
        && let Ok(range) = unsafe { text_pat.DocumentRange() }
        && let Ok(bstr) = unsafe { range.GetText(MAX_READ_CHARS) }
    {
        return Some(bstr.to_string());
    }
    None
}

struct ComGuard;

impl ComGuard {
    fn init() -> windows::core::Result<Self> {
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.ok()?;
        Ok(Self)
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}
