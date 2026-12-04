//! Labs › Keep AirPods in stereo strings: the Labs card title and summary.
//!
//! Not yet reviewed by native speakers, like their neighbouring tables.

/// Columns: Polish, Chinese (Simplified), Japanese, German, Spanish, Ukrainian.
#[rustfmt::skip]
pub(super) const TRANSLATIONS: &[(&str, [&str; 6])] = &[
    ("Keep AirPods in stereo", ["Utrzymuj AirPods w stereo", "让 AirPods 保持立体声", "AirPods をステレオのままにする", "AirPods in Stereo halten", "Mantener los AirPods en estéreo", "Тримати AirPods у стерео"]),
    ("Keep AirPods Pro 2 and later or AirPods 4 in 48 kHz stereo instead of call quality while Hex uses their microphone. Only switches when nothing is playing and no call uses them, and applies the next time the microphone opens (macOS 26 or later).", ["Utrzymuje AirPods Pro 2 i nowsze lub AirPods 4 w stereo 48 kHz zamiast jakości rozmowy, gdy Hex używa ich mikrofonu. Przełącza tylko, gdy nic nie gra i żadna rozmowa ich nie używa, a zmiana działa przy następnym otwarciu mikrofonu (macOS 26 lub nowszy).", "当 Hex 使用 AirPods Pro 2 及更新机型或 AirPods 4 的麦克风时，让它们保持 48 kHz 立体声而非通话音质。仅在没有播放音频且没有通话占用时切换，并在下次打开麦克风时生效（macOS 26 或更高版本）。", "Hex が AirPods Pro 2 以降または AirPods 4 のマイクを使用している間、通話品質ではなく 48 kHz ステレオのままにします。何も再生しておらず通話にも使われていないときだけ切り替わり、次にマイクを開いたときに適用されます（macOS 26 以降）。", "Hält AirPods Pro 2 und neuer oder AirPods 4 in 48-kHz-Stereo statt Anrufqualität, solange Hex ihr Mikrofon nutzt. Schaltet nur um, wenn nichts abgespielt wird und kein Anruf sie nutzt, und gilt ab dem nächsten Öffnen des Mikrofons (macOS 26 oder neuer).", "Mantiene los AirPods Pro 2 o posteriores o los AirPods 4 en estéreo a 48 kHz en lugar de calidad de llamada mientras Hex usa su micrófono. Solo cambia cuando no se reproduce nada ni hay una llamada usándolos, y se aplica la próxima vez que se abra el micrófono (macOS 26 o posterior).", "Тримає AirPods Pro 2 і новіші або AirPods 4 у стерео 48 кГц замість телефонної якості, поки Hex використовує їхній мікрофон. Перемикає лише тоді, коли нічого не відтворюється і їх не використовує дзвінок, і діє з наступного відкриття мікрофона (macOS 26 або новіша)."]),
];

pub(super) const FRENCH: &[(&str, &str)] = &[
    ("Keep AirPods in stereo", "Garder les AirPods en stéréo"),
    (
        "Keep AirPods Pro 2 and later or AirPods 4 in 48 kHz stereo instead of call quality while Hex uses their microphone. Only switches when nothing is playing and no call uses them, and applies the next time the microphone opens (macOS 26 or later).",
        "Garde les AirPods Pro 2 et ultérieurs ou les AirPods 4 en stéréo 48 kHz plutôt qu'en qualité d'appel pendant que Hex utilise leur micro. Ne bascule que si rien n'est en lecture et qu'aucun appel ne les utilise, et s'applique à la prochaine ouverture du micro (macOS 26 ou ultérieur).",
    ),
];

pub(super) const PORTUGUESE: &[(&str, &str)] = &[
    ("Keep AirPods in stereo", "Manter AirPods em estéreo"),
    (
        "Keep AirPods Pro 2 and later or AirPods 4 in 48 kHz stereo instead of call quality while Hex uses their microphone. Only switches when nothing is playing and no call uses them, and applies the next time the microphone opens (macOS 26 or later).",
        "Mantém AirPods Pro 2 ou posteriores ou AirPods 4 em estéreo de 48 kHz em vez de qualidade de chamada enquanto o Hex usa o microfone deles. Só alterna quando nada está tocando e nenhuma chamada os usa, e vale a partir da próxima vez que o microfone abrir (macOS 26 ou posterior).",
    ),
];

pub(super) const RUSSIAN: &[(&str, &str)] = &[
    ("Keep AirPods in stereo", "Держать AirPods в стерео"),
    (
        "Keep AirPods Pro 2 and later or AirPods 4 in 48 kHz stereo instead of call quality while Hex uses their microphone. Only switches when nothing is playing and no call uses them, and applies the next time the microphone opens (macOS 26 or later).",
        "Оставляет AirPods Pro 2 и новее или AirPods 4 в стерео 48 кГц вместо телефонного качества, пока Hex использует их микрофон. Переключает, только когда ничего не играет и их не использует звонок, и действует со следующего открытия микрофона (macOS 26 или новее).",
    ),
];

pub(super) const HUNGARIAN: &[(&str, &str)] = &[
    ("Keep AirPods in stereo", "AirPods sztereóban tartása"),
    (
        "Keep AirPods Pro 2 and later or AirPods 4 in 48 kHz stereo instead of call quality while Hex uses their microphone. Only switches when nothing is playing and no call uses them, and applies the next time the microphone opens (macOS 26 or later).",
        "Az AirPods Pro 2 vagy újabb, illetve az AirPods 4 hívásminőség helyett 48 kHz-es sztereóban marad, amíg a Hex a mikrofonját használja. Csak akkor vált, ha semmi sem szól és hívás sem használja, és a mikrofon következő megnyitásától érvényes (macOS 26 vagy újabb).",
    ),
];

pub(super) const TURKISH: &[(&str, &str)] = &[
    ("Keep AirPods in stereo", "AirPods'u stereoda tut"),
    (
        "Keep AirPods Pro 2 and later or AirPods 4 in 48 kHz stereo instead of call quality while Hex uses their microphone. Only switches when nothing is playing and no call uses them, and applies the next time the microphone opens (macOS 26 or later).",
        "Hex mikrofonlarını kullanırken AirPods Pro 2 ve sonrasını ya da AirPods 4'ü arama kalitesi yerine 48 kHz stereoda tutar. Yalnızca hiçbir şey çalmıyorken ve bir arama onları kullanmıyorken geçiş yapar; mikrofon bir sonraki açılışında geçerli olur (macOS 26 veya üstü).",
    ),
];
