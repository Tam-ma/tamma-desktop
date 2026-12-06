//! A command line as a handoff record keeps it: default deny, as
//! [`tamma_core::act_events::shown_command`] shows it in the act events (one reader for both,
//! #547), so a command an attempt ran reads the same in the handoff record as there, plus the
//! personal-detail scrub and a limit of the record's own.
//!
//! Shown: each program, operators and redirections, option names, an environment variable's
//! name, URLs without their credentials, path, query and fragment, and the few argument
//! positions act_events names, when they are plain names. Everything else is `<arg>`: every
//! option value, every other argument, environment values, a shell's `-c` script and any word
//! that expands a command (`$(…)`, `${…}`). Heredoc bodies and comments are left out. A word
//! holding a backslash, a control or a BiDi character is never shown, and after a `\` before a
//! CRLF no word is.

use tamma_core::redact::redact_personal;

use crate::record_text::clip_chars;

/// A command line as a handoff record keeps it (see the module docs), at most `max` characters.
pub(crate) fn shown_command(command: &str, max: usize) -> String {
    let line = tamma_core::act_events::shown_command_unclipped(command.trim(), None);
    clip_chars(&redact_personal(&line), max)
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAX: usize = 300;

    #[test]
    fn command_lines_keep_what_tracing_needs_and_lose_every_secret() {
        // Token-shaped values are built at run time: no secret-shaped literal in the source.
        let bearer = ["Bearer ", "sk", "-live-", "1234567890abcdef"].concat();
        let cred = ["us", "er:p", "w"].concat();
        // A password with no recognisable shape, built at run time.
        let pw = ["qu", "ietm", "oss7"].concat();
        let login = ["a", ":", &pw].concat();
        // A user name and Windows paths under it, joined at run time.
        let name = ["al", "ice"].concat();
        let win = ["C:", "Users", &name, "bin", "x.exe"].join("\\");
        let win_file = ["C:", "Users", &name, "f"].join("\\");
        let pin = ["12", "34"].concat();
        let cases: Vec<(String, &str)> = vec![
            // Shown: programs, operators, option names, variable names, URLs without their
            // credentials, query and fragment.
            (
                format!("API_TOKEN=abc123 curl -H 'Authorization: {bearer}' /w/repo/src"),
                "API_TOKEN=[REDACTED] curl -H <arg> <arg>",
            ),
            (
                format!("curl -u {cred} 'https://{cred}@api.vendor.example/v1?sig=abc&key=def#f'"),
                "curl -u <arg> https://api.vendor.example/<arg>",
            ),
            // Unquoted, `&` ends the command (as the shell reads it).
            (
                "curl https://h.example/v1?sig=abc&key=def".into(),
                "curl https://h.example/<arg> & key=<arg>",
            ),
            (
                format!("mysql --password {pw} -p{pw} --user=root -h db.internal"),
                "mysql --password <arg> -p<arg> --user=<arg> -h <arg>",
            ),
            // A heredoc's body and a here-string are content.
            (
                "cat <<'EOF' > notes.txt\nthe secret plan\nEOF\necho done".into(),
                "cat << EOF > notes.txt ; echo <arg>",
            ),
            ("cat <<< 'the secret'".into(), "cat <<< <arg>"),
            // Scripts, inline code and messages are content: only that they ran is kept.
            ("python3 -c \"import os\"".into(), "python3 -c <arg>"),
            (
                format!("bash -lc \"git commit -m 'm' && curl -u {cred} https://x.example/a\""),
                "bash -lc <arg>",
            ),
            (
                "git commit -am 'fix the leak' && git tag -mrelease v1".into(),
                "git commit -a<arg> <arg> && git tag -m<arg> <arg>",
            ),
            (
                format!("git commit -m \"$(cat <<'EOF'\nline with {bearer}\n--password=x\nEOF\n)\" && ls {pw}"),
                "git commit -m <arg>",
            ),
            // Named, value-safe positions: git refs and paths, file paths, subcommands.
            (
                "git -C /w/repo push origin main --force".into(),
                "git -C <arg> push origin main --force",
            ),
            (
                "ls -la src | wc -l 2>/dev/null && rm -rf target".into(),
                "ls -la src | wc -l 2> /dev/null && rm -rf target",
            ),
            (
                format!("git clone https://{cred}@github.com/o/r.git"),
                "git clone https://github.com/<arg>",
            ),
            ("cargo test -p core --lib".into(), "cargo test -p core --lib"),
            ("sudo -u root ./deploy.sh".into(), "sudo -u root ./deploy.sh"),
            ("echo $SECRET_VALUE # a comment".into(), "echo <arg>"),
            // A login shows its destination's host; a script its path; nothing after either.
            (
                format!("ssh -vi ~/.ssh/k -o 'ProxyCommand=x' deploy@build.vendor.io 'echo {pw}'"),
                "ssh -vi <arg> -o <arg> <arg>@build.vendor.io <arg>",
            ),
            (
                format!("python app.py --prompt 'write a poem' {pw}"),
                "python app.py --prompt <arg> <arg>",
            ),
            (format!("ssh '{cred}@h.example'"), "ssh <arg>"),
            // Every other program: option names only.
            (
                format!("redis-cli -h cache.internal -a {pw} GET k"),
                "redis-cli -h <arg> -a <arg> <arg> <arg>",
            ),
            (
                format!("htpasswd -b .htpasswd admin {pw}"),
                "htpasswd -b <arg> <arg> <arg>",
            ),
            (
                format!("http -a {cred} example.org && xh -a {cred} example.org"),
                "http -a <arg> <arg> && xh -a <arg> <arg>",
            ),
            (
                format!("pwsh -Command \"Get-Secret {pw}\""),
                "pwsh -C<arg> <arg>",
            ),
            // Wrappers: the inner command's words are read by the same rules.
            (
                format!("docker exec c curl -u {login} https://h.example/x"),
                "docker exec <arg> <arg> -u <arg> https://h.example/<arg>",
            ),
            (
                format!("docker run --rm img psql -W {pw}"),
                "docker run --rm <arg> <arg> -W <arg>",
            ),
            (
                format!("docker exec c bash -c \"echo {pw}\""),
                "docker exec <arg> <arg> -c <arg>",
            ),
            (
                format!("find . -name '*.rs' -exec curl -u {login} {{}} +"),
                "find <arg> -name <arg> -exec <arg> -u <arg> <arg> <arg>",
            ),
            (
                format!("cargo run -- curl -u {login}"),
                "cargo run -- <arg> -u <arg>",
            ),
            (format!("npx some-cli login {pw}"), "npx <arg> <arg> <arg>"),
            (
                format!("uv run python -c 'print({pw})'"),
                "uv run <arg> -c <arg>",
            ),
            (
                format!("git rebase -i --exec 'curl -u {login}' main"),
                "git rebase -i --exec <arg> <arg>",
            ),
            (
                format!("timeout 30 curl -u {cred} https://x.example && xargs curl -u {cred}"),
                "timeout 30 curl -u <arg> https://x.example/ && xargs curl -u <arg>",
            ),
            (
                format!("sudo -S curl -u {cred} https://x.example"),
                "sudo -S curl -u <arg> https://x.example/",
            ),
            ("sudo -n rm -rf target".into(), "sudo -n rm -rf target"),
            (
                format!("env -S 'curl -u {cred}' && env -S'x {pw}' && sudo -uroot whoami"),
                "env -S <arg> && env -S<arg> && sudo -u<arg> whoami",
            ),
            // A word that expands a command is never shown, quoted or not.
            (
                format!("cat \"$(curl -u {login} https://h.example)\" `echo {pw}` <(echo {pw})"),
                "cat <arg> <arg> <arg>",
            ),
            (
                format!("ls `cat a {pw}` x && ls $(cat {pw} b) y"),
                "ls <arg> x && ls <arg> y",
            ),
            // A substitution holding anything but plain content (here an escape) runs to the
            // end of the input, since where it ends can't be told without a shell.
            (format!("ls $(echo \\) {pw}) x && cat {pw}"), "ls <arg>"),
            (format!("ls `echo \\` {pw}` y && cat {pw}"), "ls <arg>"),
            // Plain content ends where the shell ends it.
            (
                "ls $(git rev-parse --show-toplevel) `date +%s` \"$(pwd)/x\" src".into(),
                "ls <arg> <arg> <arg> src",
            ),
            // A heredoc, a comment or a statement inside one may hold its close.
            (format!("ls $(cat <<E\n)\nE\n) {pw} && cat {pw}"), "ls <arg>"),
            (format!("ls $(echo # )\n{pw}) && cat {pw}"), "ls <arg>"),
            (
                format!("ls $(case x in a) {pw};; esac) && cat {pw}"),
                "ls <arg>",
            ),
            // `case` is found next to any non-letter, not only a blank.
            (
                format!("ls $(!case x in a) {pw};; esac) && cat {pw}"),
                "ls <arg>",
            ),
            (format!("ls \"$(cat \"f\"; ls {pw})\" && cat {pw}"), "ls <arg>"),
            (
                format!("ls $(echo \"$(echo \")\")\" {pw}) x && cat {pw}"),
                "ls <arg>",
            ),
            // A URL's path may be the secret (a webhook's): only its scheme and host.
            (
                format!("notify https://hooks.example/services/{pw} && curl https://x.example/"),
                "notify https://hooks.example/<arg> && curl https://x.example/",
            ),
            // Git subcommands that run a command show nothing after them.
            (
                format!("git bisect run curl -u {login} h && git submodule foreach 'echo {pw}'"),
                "git bisect <arg> <arg> -u <arg> <arg> && git submodule <arg> <arg>",
            ),
            // Positional secrets.
            (format!("cargo login {pw}"), "cargo login <arg>"),
            (
                format!("npm config set //registry.example/:_authToken {pw}"),
                "npm config <arg> <arg> <arg>",
            ),
            (
                format!("git config user.password {pw}"),
                "git config <arg> <arg>",
            ),
            (format!("npm publish --otp {pw}"), "npm publish --otp <arg>"),
            // Option values: every one hidden.
            (
                format!("curl --url-query k={pw} https://h.example && wget --body-data {pw} https://h.example"),
                "curl --url-query <arg> https://h.example/ && wget --body-data <arg> https://h.example/",
            ),
            (
                format!("gh api -f t={pw} -F a=b -H 'X: {pw}' --title {pw} repos/o/r"),
                "gh api -f <arg> -F <arg> -H <arg> --title <arg> <arg>",
            ),
            (
                format!("docker run -e TOKEN_X={pw} --env=A=b img"),
                "docker run -e <arg> --env=<arg> <arg>",
            ),
            // Search patterns: a pattern may be the very credential searched for.
            (
                format!("grep -rn {pw} src && rg {pw} && sed -n '/{pw}/p' f && git log --grep {pw}"),
                "grep -r<arg> <arg> <arg> && rg <arg> && sed -n <arg> <arg> && git log --grep <arg>",
            ),
            (
                format!("git grep {pw} && git log -S{pw}"),
                "git grep <arg> && git log -S<arg>",
            ),
            // A quoted assignment is still a name and a value.
            (format!("'GH_PAT={pw}' gh pr list"), "GH_PAT=<arg> gh pr <arg>"),
            (
                format!("make DEPLOY_REGION={pw} deploy"),
                "make DEPLOY_REGION=<arg> deploy",
            ),
            // A backslash may be a Windows separator: a word holding one is never shown.
            (format!("{win} -v"), "<arg> -v"),
            (format!("\"{win}\" -v"), "<arg> -v"),
            (
                format!("cat {win_file} && cat \"{win_file}\" && cat '{win_file}'"),
                "cat <arg> && cat <arg> && cat <arg>",
            ),
            // A heredoc delimiter holding a backslash: the body runs to the end.
            (
                format!("cat <<\\EOF\n{pw}\nEOF\nls {pw}"),
                "cat << <arg>",
            ),
            (
                format!("cat <<\"E\\OF\"\nEOF\ncat {pw}\nE\\OF"),
                "cat << <arg>",
            ),
            (
                format!("cat <<'E\\OF'\nEOF\ncat {pw}\nE\\OF"),
                "cat << <arg>",
            ),
            // A parameter expansion is one word.
            (format!("ls ${{a:-x {pw} y}} z"), "ls <arg> z"),
            // An expansion inside another may hold its close: it runs to the end.
            (format!("ls ${{A:-$(x }} {pw})}} && cat {pw}"), "ls <arg>"),
            (format!("ls $(echo ${{x)}} {pw}) && cat {pw}"), "ls <arg>"),
            (format!("ls $(a <(b) {pw}) && cat {pw}"), "ls <arg>"),
            ("ls $((1 + 2)) src".into(), "ls <arg> src"),
            (format!("ls $(echo ${{a:-)}} {pw}) && cat {pw}"), "ls <arg>"),
            (format!("ls ${{a:-$(echo }} {pw})}} && cat {pw}"), "ls <arg>"),
            // A parameter expansion in an option's value: the whole word is hidden.
            ("ls --opt=${X} src".into(), "ls <arg> src"),
            // ANSI-C quoting with an escape runs to the end.
            (format!("ls $'it\\'s {pw} x' {pw}"), "ls <arg>"),
            ("ls $'plain' src".into(), "ls <arg> src"),
            // An assignment needs a variable's name.
            (
                format!("http://u:{pw}@h.example/p=1 curl"),
                "<arg> <arg>",
            ),
            // Logins, another user's home and scp-style paths are hidden.
            (format!("ls ~{name}/x ~/y ~"), "ls <arg> ~/y ~"),
            // A password may hold `@`: a word with more than one is never shown.
            (
                format!("ls zq:p@{pw}@host.example zq:p@{pw}@host.example:{name}/r.git"),
                "ls <arg> <arg>",
            ),
            // A login or URL is no program: nothing after it is read as its arguments.
            (
                format!("zq@host.example {pw} && zq:p@host.example {pw}"),
                "<arg> <arg> && <arg> <arg>",
            ),
            (
                format!("git clone git@github.com:{name}/repo.git && ssh {name}@host.example"),
                "git clone <arg>@github.com:<arg> && ssh <arg>@host.example",
            ),
            // Names that are safe and say what ran.
            (
                format!("npm run build -- --x {pw} && pnpm run lint && yarn run Test"),
                "npm run build -- --x <arg> && pnpm run lint && yarn run <arg>",
            ),
            (
                "cargo test -p tamma-core act_events && make build".into(),
                "cargo test -p tamma-core <arg> && make build",
            ),
            ("head -20 src/a.rs".into(), "head -20 src/a.rs"),
            // A longer number is no count, and none of it is shown.
            (format!("head -{} src/a.rs", "1234567"), "head -<arg> <arg>"),
            ("cargo build -p ../x".into(), "cargo build -p <arg>"),
            // Only in this copy so far: one row per form, so one failure hides no other.
            // Values sent as form data.
            (
                format!("curl --data-urlencode 'pw={pw}' -d k={pw} https://x.example"),
                "curl --data-urlencode <arg> -d <arg> https://x.example/",
            ),
            // A password piped into `sudo -S`.
            (format!("echo {pw} | sudo -S ls"), "echo <arg> | sudo -S ls"),
            // A URL holding a backslash is never parsed: one would end its authority early.
            (
                format!("curl https://bot:{pin}\\@h.example/x"),
                "curl <arg>",
            ),
            // A login whose password holds `@`.
            (format!("ssh u:{pw}@x@h.example"), "ssh <arg>"),
            // A URL whose password holds `@`: only its scheme and host.
            (
                format!("git clone https://u:pa@{pw}@localhost/x"),
                "git clone https://localhost/<arg>",
            ),
            // An scp-style path without a login.
            (
                format!("git clone host.example:{name}/r.git"),
                "git clone <arg>",
            ),
            // A parameter expansion inside a command substitution can't move where it ends.
            (
                format!("echo $(echo ${{x:-)}} ; {pw})"),
                "echo <arg>",
            ),
            // ANSI-C quoting with an escaped quote runs to the end of the input.
            (
                format!("mysql -p $'{pw}\\' x' && ls src"),
                "mysql -p <arg>",
            ),
            // A heredoc ends only at a line that is exactly its delimiter.
            (
                format!("cat <<EOF\n  EOF\n{pw}\nEOF\nls src"),
                "cat << EOF ; ls src",
            ),
            // `<<-` drops leading tabs only.
            (
                format!("cat <<-EOF\n  EOF\n{pw}\n\t\tEOF\nls src"),
                "cat <<- EOF ; ls src",
            ),
            // A `:` before the `@` is a login with its password, or a path holding `@`.
            (format!("ls u:p@{pw}"), "ls <arg>"),
            (format!("ssh u:{pw}@h.example"), "ssh <arg>"),
            (format!("git clone u:{pw}@h.example:r"), "git clone <arg>"),
            // A heredoc or here-string after a fd number.
            (format!("x 3<<EOF\n{pw}\nEOF\nls src"), "x 3<< EOF ; ls src"),
            (format!("exec 3<<EOF\n{pw}\nEOF"), "exec 3<< EOF"),
            (format!("cat 0<<-EOF\n\t{pw}\n\tEOF\nls src"), "cat 0<<- EOF ; ls src"),
            (format!("cat >f 1<<EOF\n{pw}\nEOF"), "cat > f 1<< EOF"),
            (format!("cat 0<<<{pw}"), "cat 0<<< <arg>"),
            (format!("cat 10<<EOF\n{pw}\nEOF"), "cat 10<< EOF"),
            // A line continuation inside an operator: still a heredoc.
            (
                format!("cat <\\\n<EOF |\n{pw}\nEOF\nwc -l"),
                "cat << EOF | ; wc -l",
            ),
            // A backslash delimiter: a line spelled like it doesn't end the body.
            (format!("cat <<\\EOF\n\\EOF\n{pw}"), "cat << <arg>"),
            // A delimiter holding `$`, or followed by a no-break space, has no earlier end.
            (format!("cat <<$'EOF'\n$EOF\n{pw}\nEOF"), "cat << <arg>"),
            (format!("cat <<EOF\u{a0}\nEOF\n{pw}"), "cat << <arg>"),
            // A word holding a control or BiDi character is hidden whole, never split.
            (format!("echo\u{b}{pw}"), "<arg>"),
            (format!("ls x\u{1b}{pw}"), "ls <arg>"),
            (format!("cat a\u{0}{pw}"), "cat <arg>"),
            (format!("git checkout main\u{1b}feature/{pw}"), "git checkout <arg>"),
            (format!("ls src\u{202e}{pw}"), "ls <arg>"),
            // A `\r` is a character, as in the shell: an `EOF\r` line doesn't end the body, a
            // `\` escapes it rather than continuing the line, and a delimiter followed by a
            // control character has no earlier end.
            (format!("cat <<EOF\nEOF\r\n{pw}\nEOF"), "cat << EOF"),
            (
                format!("curl -u \\\r\n  user:{pw} https://x.example"),
                "curl -u <arg> ; <arg> <arg>",
            ),
            (
                format!("cat <<EO\\\r\nF\nEOF\n{pw}\nEO\r\nls"),
                "cat << <arg>",
            ),
            (format!("cat <<EOF\u{1b}\nEOF\n{pw}"), "cat << <arg>"),
            // Two heredocs on one line: both bodies are left out.
            (
                format!("{{ cat <&3; cat <&4; }} 3<<A 4<<B\nx\nA\n{pw}\nB\nls"),
                "<arg> <arg> <& 3 ; cat <& 4 ; <arg> 3<< A 4<< B ; ls",
            ),
            // An operator is at most three characters (`<<<-x` is a here-string of `-x`), and
            // `;` takes nothing after it.
            (format!("cat <<<-{pw}"), "cat <<< <arg>"),
            ("ls;>f".into(), "ls ; > f"),
            // A body line ending in a continuation (unquoted delimiter) joins the next, which
            // then doesn't end the body; quoted, the body reads no `\`.
            (format!("cat <<EOF\nfoo\\\nEOF\n{pw}\nEOF\nls"), "cat << EOF ; ls"),
            (
                format!("cat <<-EOF\n\tfoo\\\n\tEOF\n{pw}\n\tEOF\nls"),
                "cat <<- EOF ; ls",
            ),
            ("cat <<'EOF'\nfoo\\\nEOF\nls src".into(), "cat << EOF ; ls src"),
            // A here-string opens no heredoc: the next line is a command.
            ("cat <<<w\nls src".into(), "cat <<< <arg> ; ls src"),
            // A quoted number is a word, not the operator's fd.
            (format!("cat \"3\"<<EOF\n{pw}\nEOF\nls"), "cat 3 << EOF ; ls"),
            // More than one `@`: a password may hold one.
            (format!("ssh u@{pw}@h.example"), "ssh <arg>"),
            // A number given as an option is shown only as `head`'s or `tail`'s count.
            (format!("cargo run -- -{pin}"), "cargo run -- -<arg>"),
            (format!("tool -{pin}"), "tool -<arg>"),
            (format!("tail -{pin} f"), "tail -1234 f"),
            (format!("head -{pin}5 f"), "head -<arg> <arg>"),
            // An operator glued to `<<` is an operator of its own, and the heredoc still opens.
            (
                format!("echo hi &<<EOF\n{pw}\nEOF\necho after"),
                "echo <arg> & << EOF ; echo <arg>",
            ),
            (
                format!("true &&<<EOF\n{pw}\nEOF\necho after"),
                "true && << EOF ; echo <arg>",
            ),
            (
                format!("echo x |<<EOF\n{pw}\nEOF\necho after"),
                "echo <arg> | << EOF ; echo <arg>",
            ),
            (
                format!("false ||<<EOF\n{pw}\nEOF\necho after"),
                "false || << EOF ; echo <arg>",
            ),
            (
                format!("(<<EOF cat\n{pw}\nEOF\n)\necho after"),
                "( << EOF cat ; ) ; echo <arg>",
            ),
            (
                format!("cat <-<<EOF\n{pw}\nEOF\necho after"),
                "cat < - << EOF ; echo <arg>",
            ),
            // After a `\` before a CRLF (no continuation to the shell), no word is shown.
            (
                format!("curl -u \\\r\n {pw} https://h.example/x"),
                "curl -u <arg> ; <arg> <arg>",
            ),
            (
                format!("cat <\\\r\n<EOF\n{pw}\nEOF\nls src"),
                "cat < <arg> ; < <arg> ; <arg> ; <arg> ; <arg> <arg>",
            ),
            // Lines that join into the delimiter: the body runs to the end.
            (
                format!("cat <<EOF\nEO\\\nF\ncat <<X\nEOF\n{pw}\nX\nls src"),
                "cat << EOF",
            ),
            (format!("cat <<EOF\n\\\nEOF\necho after {pw}"), "cat << EOF"),
            // An even run of `\` is escaped backslashes: no join.
            ("cat <<EOF\nx\\\\\nEOF\nls src".into(), "cat << EOF ; ls src"),
        ];
        // A failure names the case by its place and what was wanted, never the input or the
        // output: either may hold the secret.
        let wrong: Vec<String> = cases
            .iter()
            .enumerate()
            .filter(|(_, (c, shown))| shown_command(c, MAX) != *shown)
            .map(|(i, (_, shown))| format!("case #{i}: want {shown}"))
            .collect();
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
        // A Windows home's user name is nowhere in the record, quoted or not.
        for command in [
            format!("{win} -v"),
            format!("\"{win}\" -v"),
            format!("cat {win_file}"),
            format!("cat \"{win_file}\""),
            format!("cat '{win_file}'"),
        ] {
            assert!(
                !shown_command(&command, MAX).contains(&name),
                "a Windows home's user name is still there"
            );
        }
        let long = "a ".repeat(1000);
        assert_eq!(
            shown_command(&format!("x {long}"), MAX).chars().count(),
            MAX
        );
        assert_eq!(shown_command("a\nb", MAX), "a ; b");
        // An assignment is a whole word whose name is an identifier.
        assert_eq!(
            shown_command("FOO=1 BAR_2=x env", MAX),
            "FOO=<arg> BAR_2=<arg> env"
        );
    }
}
