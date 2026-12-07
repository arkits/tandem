//! Heuristic spam filter for conversations.
//!
//! It only looks at threads from senders that are not in the phone's contacts and
//! that the user has never replied to. Each message gets a score built from
//! keyword groups (scams, political texts, polls, promos, wrong-number openers, …)
//! minus points for transactional texts (one-time codes, deliveries, card alerts),
//! which are usually wanted even though the sender is unknown.

/// Score at or above which a message counts as spam.
const THRESHOLD: i32 = 3;

/// Whether a conversation should be hidden as spam.
///
/// `known`: some address in the thread is a contact.
/// `replied`: the user has sent at least one message in the thread.
/// `body`: the latest incoming message.
pub fn is_spam(addresses: &[String], known: bool, replied: bool, body: &str) -> bool {
    !known && !replied && score(addresses, body) >= THRESHOLD
}

/// Spam score of one incoming message from an unknown sender.
pub fn score(addresses: &[String], body: &str) -> i32 {
    let raw = body.trim();
    if raw.is_empty() {
        return 0;
    }
    let t = raw.to_lowercase();
    let mut s = 0;

    // Sender. Short codes are carrier-vetted businesses; email-to-SMS senders
    // are almost always phishing. Verified RCS business agents end in rbm.goog.
    let sender = addresses.first().map(|a| a.trim()).unwrap_or("");
    let short_code = addresses.len() == 1
        && (5..=6).contains(&sender.len())
        && sender.bytes().all(|b| b.is_ascii_digit());
    if short_code {
        s -= 1;
    }
    if sender.contains('@') && !sender.ends_with("@rbm.goog") {
        s += 4;
    }

    // Lookalike letters: 𝕗𝕒𝕟𝕔𝕪 math alphabets, or Cyrillic/Greek mixed into Latin
    // words to slip past carrier filters.
    // Invisible characters inside words ("U\u{FEFF}SPS"), and capital I standing in
    // for l ("biIIing", "Iocked").
    if raw
        .chars()
        .any(|c| ('\u{1D400}'..='\u{1D7FF}').contains(&c))
        || mixed_script(raw)
        || hidden_chars(raw)
        || fake_l(raw)
    {
        s += 4;
    }

    s += group(&t, SCAM, 3, 6);
    s += group(&t, POLITICAL, 3, 6);
    s += group(&t, SURVEY, 2, 4);
    s += group(&t, JOBS, 2, 4);
    s += group(&t, MARKETING, 1, 3);
    s += group(&t, OPTED_OUT, 4, 4);
    if mentions_prop(&t) {
        s += 3;
    }
    if price_off(&t) {
        s += 2;
    }
    let link = links(&t);
    s += link.points;
    if wrong_number_opener(&t) {
        s += 4;
    }
    // "Reply STOP to opt out" marks bulk sending; with a link it is almost always
    // a promo.
    if group(&t, OPT_OUT_FOOTER, 1, 1) > 0 {
        s += match (link.any, raw.chars().count() < 140) {
            // "Our Friday drop is here! https://… Reply STOP to optout"
            (true, true) => 3,
            (true, false) => 2,
            _ => 1,
        };
    }
    // A bare domain and little else: "bQW s0ft-girls.show.⚡ 927".
    if link.bare && raw.chars().count() <= 60 {
        s += 3;
    }

    // Transactional texts.
    if one_time_code(&t) {
        s -= 5;
    }
    s -= group(&t, TRANSACTIONAL, 3, 3);
    s
}

fn group(t: &str, words: &[&str], each: i32, cap: i32) -> i32 {
    (words.iter().filter(|w| t.contains(*w)).count() as i32 * each).min(cap)
}

const SCAM: &[&str] = &[
    "earn $",
    "per day",
    "a day from",
    "work from home",
    "account is on hold",
    "account is temporar",
    "on hold for verification",
    "has been declined",
    "has been failed",
    "has been locked",
    "temporarily locked",
    "suspicious transaction",
    "deactivated your account",
    "unauthorized third party",
    "verify your payment",
    "respond ok",
    "respond with ok",
    "reply ok",
    "storage space",
    "storage capacity",
    "run out of file storage",
    "outstanding balance",
    "outstanding tax",
    "confirm the shipping address",
    "waiting for you to confirm",
    "courier issue",
    "you've won",
    "youve won",
    "you have won",
    "free sample",
    "complimentary sample",
    "cbd",
    "keto",
    "gummies",
    "dr. oz",
    "dr oz",
    "doctor oz",
    "oprah",
    "giving out",
    "giveaway",
    "gift card",
    "free gift",
    "no-cost gift",
    "no cost gift",
    "complimentary reward",
    "chat.whatsapp.com",
    "incomplete address",
    "cannot be delivered",
    "delivery failed",
    "delivery error",
    "package is on hold",
    "package is currently on hold",
    "update immediately",
    "may have been compromised",
    "is locked",
    "lose 40lbs",
    "lose 25 pounds",
    "daily profits",
    "insider information",
];

const POLITICAL: &[&str] = &[
    "vote ",
    "vote!",
    "vote.",
    "voting",
    "voters",
    "ballot",
    "election",
    "paid for by",
    "paid by ",
    "fppc",
    "top funder",
    "chip in",
    "donate",
    "stoptoend",
    "stop2end",
    "candidate",
    "campaign",
    "state senate",
    "congress",
    "democrat",
    "republican",
    "maga",
    "measure ",
    "re-election",
    "endorse",
    "party affiliation",
    "midterm",
    "recall ",
];

const SURVEY: &[&str] = &[
    "survey",
    "poll",
    "public opinion",
    "your opinion",
    "research",
    "questionnaire",
    "voice heard",
    "rate your experience",
    "how satisfied",
    "scale of 1",
    "your feedback",
    "share your delivery experience",
];

const JOBS: &[&str] = &[
    "recruit",
    "position",
    "opportunit",
    "part time",
    "part-time",
    "remote team",
    "work from home",
    "job requirement",
    "talent",
    "hiring",
    "remote",
    "virtual",
    "share more",
    "share some",
];

const MARKETING: &[&str] = &[
    "use code",
    "promo",
    "coupon",
    "sale ",
    "savings",
    "deals",
    "limited",
    "offer",
    "shop now",
    "order now",
    "buy now",
    "don't miss",
    "only for you",
    "exclusive",
    "special gift",
    "claim",
    "free ",
    "tickets",
    "happy birthday",
    "happy diwali",
    "wishing you",
    "points",
    "rewards",
    "vip program",
    "drop is here",
    "we miss you",
    "what's new",
];

const OPTED_OUT: &[&str] = &[
    "successfully unsubscribed",
    "successfully been unsubscribed",
    "have unsubscribed",
    "are unsubscribed",
    "successfully opted out",
    "been unsubscribed",
    "replied with the word",
    "no more messages will be sent",
    "been removed from",
];

const OPT_OUT_FOOTER: &[&str] = &[
    "reply stop",
    "text stop",
    "stop to opt",
    "stop to end",
    "stop to quit",
    "stop to cancel",
    "stop to unsubscribe",
    "opt out",
    "optout",
    "opt-out",
    "'stop'",
];

const TRANSACTIONAL: &[&str] = &[
    "your order",
    "order was",
    "order is",
    "delivered",
    "dropped off",
    "dasher",
    "is ready",
    "ready for pick",
    "your appointment",
    "an appointment",
    "encrypted message",
    "appointment is",
    "your table",
    "has processed",
    "transaction of",
    "chrge or hold",
    "charge or hold",
    "card ending",
    "boarding",
    "your flight",
    "power has been restored",
    "voicemail",
    "will be counted",
    "signed in to",
    "prescription",
    "your rx",
    "purchases posted",
    "on the way to",
];

/// "Prop 40", "Proposition 1", "prop40": ballot measures.
fn mentions_prop(t: &str) -> bool {
    let num = |w: &str| {
        let w = w.trim_end_matches(|c: char| !c.is_ascii_alphanumeric());
        !w.is_empty() && w.len() <= 3 && w.bytes().all(|b| b.is_ascii_digit())
    };
    let words: Vec<&str> = t.split_whitespace().collect();
    words.iter().enumerate().any(|(i, w)| {
        let rest = w
            .trim_start_matches("proposition")
            .trim_start_matches("prop");
        w.starts_with("prop")
            && (num(rest) || (rest.is_empty() && words.get(i + 1).is_some_and(|n| num(n))))
    })
}

struct Links {
    points: i32,
    /// Any link at all.
    any: bool,
    /// A domain written without a scheme or path, e.g. "soft-girls.show".
    bare: bool,
}

/// Points for suspicious links: shady TLDs, bare "word.com/AbC123" links, shorteners.
fn links(t: &str) -> Links {
    let mut l = Links {
        points: 0,
        any: false,
        bare: false,
    };
    // Split on anything that cannot be part of a URL, so "site.show.⚡" yields
    // "site.show.".
    let url_char = |c: char| c.is_ascii_alphanumeric() || "./:-_?=&%#~+@".contains(c);
    for w in t.split(|c: char| !url_char(c)).filter(|w| w.contains('.')) {
        let Some((host, path)) = link_parts(w) else {
            continue;
        };
        l.any = true;
        let schemed = w.starts_with("http");
        if !schemed && path.is_empty() && !host.starts_with("www.") {
            l.bare = true;
        }
        let tld = host.rsplit('.').next().unwrap_or("");
        if SHADY_TLDS.contains(&tld) {
            l.points += 3;
        } else if !schemed && !path.is_empty() && !host.starts_with("www.") {
            // Bare "word.com/AbC123" links are typical of bulk spam.
            l.points += 1;
        }
        if host.matches('.').count() >= 3 || SHORTENERS.contains(&host) {
            l.points += 1;
        }
    }
    l.points = l.points.min(4);
    l
}

/// "$49 off", "10% off", "upto $350 off".
fn price_off(t: &str) -> bool {
    let words: Vec<&str> = t.split_whitespace().collect();
    words.windows(2).any(|w| {
        w[1].trim_end_matches(|c: char| !c.is_alphanumeric()) == "off"
            && (w[0].starts_with('$') || w[0].ends_with('%'))
    })
}

/// Zero-width and direction marks between letters, used to dodge keyword filters.
fn hidden_chars(s: &str) -> bool {
    let hidden = |c: char| matches!(c, '\u{200B}'..='\u{200F}' | '\u{FEFF}' | '\u{2060}');
    let v: Vec<char> = s.chars().collect();
    v.windows(3)
        .any(|w| w[0].is_alphanumeric() && hidden(w[1]) && (w[2].is_alphanumeric() || hidden(w[2])))
}

/// Capital I used as a lowercase l inside a word: "biIIing", "Iocked", "EIIa".
fn fake_l(s: &str) -> bool {
    s.split(|c: char| !c.is_alphabetic()).any(|w| {
        let v: Vec<char> = w.chars().collect();
        let lower_after_i = |i: usize| v.get(i + 1).is_some_and(|c| c.is_lowercase() || *c == 'I');
        // Apart from the fake l's, the word is lowercase (rules out codes and
        // acronyms like "CtgECAIS").
        let others_lower = v.iter().skip(1).all(|c| c.is_lowercase() || *c == 'I');
        v.len() >= 4
            && others_lower
            && v.iter().enumerate().any(|(i, &c)| {
                c == 'I'
                    && ((i > 0 && v[i - 1].is_lowercase() && lower_after_i(i))
                        // "Iocked": a word starting with I then a lowercase run
                        // that is not an English I-word.
                        || (i == 0 && w.starts_with("Io") && !w.starts_with("Iow")))
            })
    })
}

const SHADY_TLDS: &[&str] = &[
    "xyz",
    "info",
    "live",
    "online",
    "show",
    "chat",
    "top",
    "shop",
    "shopping",
    "discount",
    "florist",
    "limited",
    "associates",
    "click",
    "sbs",
    "cfd",
    "icu",
    "buzz",
    "rest",
    "lol",
    "cyou",
    "bond",
    "win",
    "loan",
    "vip",
];

const SHORTENERS: &[&str] = &[
    "bit.ly",
    "t.ly",
    "tinyurl.com",
    "goo.gl",
    "rb.gy",
    "cutt.ly",
];

/// Splits "https://host.tld/path" or "host.tld/path" into host and path.
fn link_parts(w: &str) -> Option<(&str, &str)> {
    let w = w
        .strip_prefix("https://")
        .or_else(|| w.strip_prefix("http://"))
        .unwrap_or(w);
    let (host, path) = w.split_once('/').unwrap_or((w, ""));
    let host = host.trim_end_matches('.');
    let (name, tld) = host.rsplit_once('.')?;
    let ok = !name.is_empty()
        && (2..=12).contains(&tld.len())
        && tld.bytes().all(|b| b.is_ascii_lowercase())
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-');
    ok.then_some((host, path))
}

/// "Hi", "Hello, Cary", "Is this Mr. Owen?", "Long time no see" … the openers of
/// wrong-number / pig-butchering scams.
fn wrong_number_opener(t: &str) -> bool {
    let words: Vec<&str> = t
        .split(|c: char| !c.is_alphanumeric() && c != '\'')
        .filter(|w| !w.is_empty())
        .collect();
    let greeting = matches!(words.first(), Some(&("hi" | "hello" | "hey" | "hii")));
    if greeting && words.len() <= 2 {
        return true;
    }
    t.len() < 120
        && [
            "is this ",
            "long time no see",
            "did you update the phone",
            "i remember this is",
            "missing you",
            "heard you're in",
            "got your number",
            "long time",
            "remember me",
            "dear friend",
            "why you don't reply",
            "do you have time",
            "any plans for today",
            "come to my office",
            "forgive me",
            "round of golf",
        ]
        .iter()
        .any(|p| t.contains(p))
        && !t.contains("http")
}

/// A one-time code: a code word plus a 4–8 digit run.
fn one_time_code(t: &str) -> bool {
    let has_word = ["code", "passcode", "pin", "otp", "verif"]
        .iter()
        .any(|w| t.contains(w));
    has_word
        && t.split(|c: char| !c.is_ascii_digit())
            .any(|d| (4..=8).contains(&d.len()))
}

/// A word that mixes Latin letters with Cyrillic or Greek lookalikes.
fn mixed_script(s: &str) -> bool {
    s.split_whitespace().any(|w| {
        let latin = w.chars().any(|c| c.is_ascii_alphabetic());
        let other = w.chars().any(|c| {
            ('\u{0370}'..='\u{03FF}').contains(&c) || ('\u{0400}'..='\u{04FF}').contains(&c)
        });
        latin && other
    }) || {
        // Whole words of lookalikes with no Latin at all, inside otherwise Latin text.
        let lookalike = s
            .chars()
            .filter(|c| {
                ('\u{0370}'..='\u{04FF}').contains(c) || ('\u{13A0}'..='\u{13FF}').contains(c)
            })
            .count();
        let latin = s.chars().filter(|c| c.is_ascii_alphabetic()).count();
        lookalike >= 5 && latin >= 1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spam(from: &str, body: &str) -> bool {
        is_spam(&[from.to_string()], false, false, body)
    }

    #[test]
    fn keeps_transactional() {
        for (from, body) in [
            ("75243", "Your Plaid verification code is: 123456. Do NOT share it with anyone."),
            ("+15555550101", "<#> Your Lyft code is 241164 Auto verification code: p6h3SR2"),
            ("+15555550102", "Your order was dropped off. Please refer to this photo your Dasher provided."),
            ("347268", "Discover Card Alert: A transaction of $17.70 at PUB. See it at https://app.discover.com/ACTVT. Text STOP to end"),
            ("xfinity_agent@rbm.goog", "Your automatic payment of $86.62 to Xfinity has processed - thank you. Review bill details here: https://t.xfin.me/0D4F2FFd TxtHelpOrStop"),
            ("+15555550103", "Hi I'm outside in the parking"),
            ("+15555550104", "Your table is ready at Mazra! Please make your way to the host stand."),
            ("+15555550105", "New voicemail from +1 408-555-0107 (00:08): No transcript available."),
            ("41575", "A message from California Secretary of State. Your ballot for the November 3 General Election was received and will be counted."),
            ("+15555550106", "Thank you for the convo yesterday! I have some good ideas now about how to work with AI."),
        ] {
            assert!(!spam(from, body), "flagged as spam: {body}");
        }
    }

    #[test]
    fn flags_junk() {
        for (from, body) in [
            ("+15555550201", "boons.io: Get 10% off this Black Friday, only for you at Apni Mandi! Use Code: BF10 Valid only today! Order: https://mcsms.io/-ms3Ux Text STOP to opt out"),
            ("+15555550202", "bQW s𝕠𝕗t-p𝕦𝕤𝕤y.show.927"),
            ("+15555550203", "Μοոіtοrеⅾ Αсtіⅴіtу bⅼосkеⅾ. Υοսr ΕᎠᎠ саrⅾ rеԛսіrеѕ аⅾⅾіtіоոаⅼ ѕесսrіtу rеⅴіеԝ http://authsupportedd.me/zyyqz"),
            ("+15555550204", "Archit EARN $544 TONIGHT * We are looking for 3 New Workers Earn $500 per day starting Tonight Go Here: leadingcouch.com/GiDVEoO"),
            ("+15555550205", "Parcel Tracking: Hi, your package with tracing number T5WZEOFH is waiting for you to confirm the shipping address: nailevidence.com/TAHQYqw"),
            ("billing9022@b94u.com", "Hi, Your netflix membership payment has been declined and account is on hold link.netflix.b81y.com"),
            ("+15555550206", "Hi"),
            ("+15555550207", "Hello, is this Mr. Owen, the tennis coach? I'm Ms. Lotus"),
            ("+15555550208", "Long time no see, Jack. Did you update the phone?"),
            ("+15555550209", "It's Steve Hilton. I'm humbly asking you to pitch in $10. Just $10 to stop the Democrats: gop1.org/ybfuw5 STOPtoEND"),
            ("+15555550210", "Billionaires got big tax breaks. Prop 40 makes them pay to protect healthcare. Voting YES? Paid for by Committee ID 1484470 Top Funder: SEIU-UHW. Stop to end"),
            ("+15555550211", "Hi Archit, CA Polls again! Take our survey about your area to make your voice heard: https://us-polls-25.com/r7TvMQ Stop to end"),
            ("+15555550212", "You have successfully been unsubscribed, you will not receive any more messages from this number. Reply START to re-subscribe."),
            ("+15555550213", "All storage space has been used. Respond OK to get link for more GBs. Stop to End"),
            ("+15555550214", "Home Depot is Giving Out 💵 http://worldlyredd.limited/TMtBBX"),
        ] {
            assert!(spam(from, body), "missed spam ({}): {body}", score(&[from.into()], body));
        }
    }

    #[test]
    fn never_flags_contacts_or_replied_threads() {
        let a = ["+15555550206".to_string()];
        assert!(!is_spam(&a, true, false, "Hi"));
        assert!(!is_spam(&a, false, true, "Hi"));
    }
}
