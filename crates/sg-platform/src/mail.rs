//! Mail that the Platform sends: the code and link that sign somebody in. How it leaves this machine
//! is behind [`MailSender`], so that tests and the demo keep it here.

use std::fmt;
use std::io::{self, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, PoisonError};

use crate::auth::ShortCode;

/// As long as an address can be (RFC 5321).
const MAX_ADDRESS_BYTES: usize = 254;

/// One address, in the form that it is stored, compared and written to. It has nothing in it that
/// could end a header or begin an option of a program.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct EmailAddress(String);

impl EmailAddress {
    /// Reads what somebody typed. Upper and lower case mean the same mailbox here, as they do
    /// everywhere people have mail.
    pub fn parse(typed: &str) -> Option<Self> {
        let address = typed.trim().to_ascii_lowercase();
        let (local, domain) = address.split_once('@')?;
        let is_word = |text: &str, others: &[u8]| {
            !text.is_empty()
                && !text.starts_with(['.', '-'])
                && !text.ends_with('.')
                && !text.contains("..")
                && text
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || others.contains(&byte))
        };
        let fits = address.len() <= MAX_ADDRESS_BYTES
            && local.len() <= 64
            && is_word(local, b".-_+!#$%&'*/=?^`{|}~")
            && is_word(domain, b".-")
            && domain.contains('.');
        fits.then_some(Self(address))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for EmailAddress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("EmailAddress(..)")
    }
}

/// A plain text mail.
#[derive(Clone)]
pub struct Mail {
    pub to: EmailAddress,
    pub subject: String,
    pub text: String,
}

impl fmt::Debug for Mail {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Mail(..)")
    }
}

/// Takes a mail and sees to its delivery. It may block.
pub trait MailSender: Send + Sync {
    fn send(&self, mail: &Mail) -> io::Result<()>;
}

/// The link opens the Passport page with the code after the `#`, which no server gets to see. The
/// player still has to press a button there, so a program that opens links in mail uses nothing up.
pub fn sign_in_mail(to: EmailAddress, public_url: &str, code: &ShortCode, minutes: u64) -> Mail {
    let code = code.grouped();
    Mail {
        to,
        subject: "Your Shared Galaxies sign-in link".to_owned(),
        text: format!(
            "Open this link in the browser where you asked for it:\n\n\
             {public_url}/passport#email={code}\n\n\
             Or type this code there: {code}\n\n\
             It works once, for {minutes} minutes. If you did not ask for it, you can ignore this \
             mail. Never give the code to anyone.\n"
        ),
    }
}

/// Hands mail to a program that takes it as `sendmail` does.
pub struct Sendmail {
    pub program: PathBuf,
    /// The `From` header. The configuration has checked it.
    pub from: String,
}

impl MailSender for Sendmail {
    fn send(&self, mail: &Mail) -> io::Result<()> {
        let mut child = Command::new(&self.program)
            .args(["-i", "--", mail.to.as_str()])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        let message = format!(
            "From: {}\nTo: {}\nSubject: {}\nMIME-Version: 1.0\n\
             Content-Type: text/plain; charset=utf-8\nAuto-Submitted: auto-generated\n\n{}",
            self.from,
            mail.to.as_str(),
            mail.subject,
            mail.text
        );
        let written = child
            .stdin
            .take()
            .expect("it is piped")
            .write_all(message.as_bytes());
        let status = child.wait()?;
        written?;
        if status.success() {
            Ok(())
        } else {
            Err(io::Error::other(format!(
                "the mail program ended with {status}"
            )))
        }
    }
}

/// Keeps mail in memory, for tests and the demo.
#[derive(Clone, Default)]
pub struct CapturedMail(Arc<Mutex<Vec<Mail>>>);

impl CapturedMail {
    /// Everything that was sent, the oldest first.
    pub fn all(&self) -> Vec<Mail> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// The code in the latest mail to this address.
    pub fn latest_code(&self, to: &str) -> Option<String> {
        let mails = self.all();
        let mail = mails.iter().rev().find(|mail| mail.to.as_str() == to)?;
        let (_, code) = mail.text.split_once("#email=")?;
        code.lines().next().map(str::to_owned)
    }
}

impl MailSender for CapturedMail {
    fn send(&self, mail: &Mail) -> io::Result<()> {
        let mut mails = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        mails.push(mail.clone());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_plain_address_is_written_to() {
        let parse = |typed: &str| EmailAddress::parse(typed).map(|address| address.0);
        assert_eq!(
            parse(" Mirren.Vos+sg@Example.ORG "),
            Some("mirren.vos+sg@example.org".into())
        );
        for wrong in [
            "",
            "mirren",
            "@example.org",
            "mirren@",
            "mirren@localhost",
            "-oQ/tmp@example.org",
            "mirren@-example.org",
            "a@example.org\nBcc: b@example.org",
            "a@example.org,b@example.org",
            "a b@example.org",
            "<a@example.org>",
            "a@b@example.org",
            "a..b@example.org",
            "ä@example.org",
        ] {
            assert_eq!(parse(wrong), None, "{wrong}");
        }
        assert_eq!(parse(&format!("a@{}.org", "b".repeat(260))), None);
    }

    #[cfg(unix)]
    #[test]
    fn a_mail_program_gets_the_whole_mail_and_its_failure_is_noticed() {
        use std::os::unix::fs::PermissionsExt;
        let folder = std::env::temp_dir().join(format!("sg-mail-{}", crate::auth::random_id()));
        std::fs::create_dir(&folder).unwrap();
        let program = folder.join("sendmail");
        let got = folder.join("got");
        let script = format!(
            "#!/bin/sh\necho \"$@\" > '{0}'\ncat >> '{0}'\n",
            got.display()
        );
        std::fs::write(&program, script).unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700)).unwrap();
        let to = EmailAddress::parse("mirren@example.org").unwrap();
        let mail = sign_in_mail(to, "https://sg.example", &ShortCode::generate(), 10);
        let from = "Shared Galaxies <no-reply@example.org>".to_owned();
        let sender = Sendmail { program, from };
        sender.send(&mail).unwrap();
        let got = std::fs::read_to_string(got).unwrap();
        assert!(got.starts_with("-i -- mirren@example.org\nFrom: Shared Galaxies <no-reply@"));
        assert!(got.contains("\n\nOpen this link") && got.contains("https://sg.example/passport#"));
        let program = "/usr/bin/false".into();
        assert!(Sendmail { program, ..sender }.send(&mail).is_err());
        std::fs::remove_dir_all(folder).unwrap();
    }
}
