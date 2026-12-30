// Runs small scripts through Microsoft's sqlcmd and through SQLCMD mode, and shows where they differ.
//
//   cargo build -p session --example sqlcmd
//   node tools/sqlcmd/compare.mjs [server]
//
// Needs target/tools/sqlcmd/sqlcmd.exe, unpacked from https://github.com/microsoft/go-sqlcmd/releases.
// It does not know the names of LocalDB, so without a server the pipe of SqlStudioDev is used.
import { execFile, execFileSync } from 'node:child_process';
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';

const pipe = () => {
  execFileSync('sqllocaldb', ['start', 'SqlStudioDev']);
  return execFileSync('sqllocaldb', ['info', 'SqlStudioDev'], { encoding: 'utf8' }).match(/np:\S+/)[0];
};
const server = process.argv[2] ?? pipe();
const theirs = resolve('target/tools/sqlcmd/sqlcmd.exe'), ours = resolve('target/debug/examples/sqlcmd.exe');

const files = {
  'two.sql': "PRINT 'two'\nGO\nPRINT 'three'\n",
  'no_end.sql': '2',
  'open.sql': "PRINT 'open'\n/* begins\n",
};
const cases = {
  '01_vars': `:setvar a hello\nPRINT '$(a)'\nPRINT '[$(a)] "$(a)"'\nSELECT '$(a)' AS [$(a)]\nGO`,
  '02_var_in_comment': `:setvar a 1\n-- $(nope)\n/* $(nope)\n $(nope) */\nPRINT '$(a)'\nGO`,
  '03_undefined': `PRINT 'before'\nGO\nPRINT '$(nope)'\nGO\nPRINT 'after'\nGO`,
  '04_quotes': `:setvar a "x ""y"" z"\nPRINT '$(a)'\nGO`,
  '05_unquoted_comment': `:setvar a abc -- why\nPRINT '$(a)'\nGO`,
  '06_removed': `:setvar a 1\n:setvar a\nPRINT 'x$(a)'\nGO\nPRINT 'end'`,
  '07_include': `PRINT 'a'\nGO\n:r inc/two.sql\nPRINT 'z'\nGO`,
  '08_include_mid': `SELECT 1,\n:r inc/no_end.sql\n, 3\nGO`,
  '09_go': `PRINT 'x'\nGO 3\nPRINT 'y'\n  go  2  \nPRINT 'z'\ngo -- done\nPRINT 'w'\nGO`,
  '10_go_in_text': `PRINT 'a\nGO\nb'\nGO\n/* \nGO\n*/ PRINT 'c'\nGO`,
  '11_nested_comment': `/* one /* two */\nGO\n*/ PRINT 'n'\nGO`,
  '12_error_exit': `:on error exit\nPRINT 'a'\nGO\nSELECT 1/0\nPRINT 'same batch'\nGO\nPRINT 'not here'\nGO`,
  '13_error_goes_on': `SELECT 1/0\nPRINT 'same batch'\nGO\nPRINT 'here'\nGO`,
  '14_error_ignore': `:on error exit\n:on error ignore\nSELECT 1/0\nGO\nPRINT 'here'\nGO`,
  '15_colon_exit': `PRINT 'a'\nGO\nPRINT 'lost?'\n:exit\nPRINT 'b'\nGO`,
  '16_colon_quit': `PRINT 'a'\nGO\nPRINT 'lost?'\n:quit\nPRINT 'b'\nGO`,
  '17_plain_exit': `PRINT 'a'\nGO\nexit\nPRINT 'b'\nGO`,
  '18_plain_quit': `PRINT 'a'\nGO\nQUIT\nPRINT 'b'\nGO`,
  '19_exit_brackets': `PRINT 'a'\nGO\nPRINT 'sent?'\n:exit()\nPRINT 'b'\nGO`,
  '20_set_in_batch': `:setvar a 1\nPRINT '$(a)'\n:setvar a 2\nPRINT '$(a)'\nGO`,
  '21_var_in_value': `:setvar a 1\n:setvar b "$(a)$(a)"\n:setvar a 9\nPRINT '$(b)'\nGO`,
  '22_spaces_in_name': `:setvar a 1\nPRINT '$( a )'\nGO`,
  '23_command_in_text': `PRINT 'x\n:setvar a 5\ny'\nGO\n/*\n:quit\n*/\nPRINT 'after'\nGO`,
  '24_case': `:SETVAR Abc 7\nPRINT '$(aBC)'\nGO`,
  '25_var_in_include': `:setvar f two\n:r inc/$(f).sql\nGO`,
  '26_env': `PRINT '$(CMP_FROM_OUTSIDE)'\nGO`,
  '27_indent': `\t  :setvar a 3\n   PRINT '$(a)'\n\tGO\nPRINT 'q'`,
  '28_only_comment': `-- nothing\nGO\nPRINT 'x'\nGO\n\nGO\nGO`,
  '29_odd_names': `:setvar a-b.c_d 4\nPRINT '$(a-b.c_d)'\nGO`,
  '30_quote_in_value': `:setvar a "it''s"\nPRINT '$(a)'\nGO\nPRINT 'next'\nGO`,
  '31_open_quote_in_value': `:setvar a "'"\nPRINT $(a)x'\nGO\nPRINT 'next'\nGO`,
  '32_open_comment_in_file': `:r inc/open.sql\nPRINT 'inside'\nGO\n*/ PRINT 'out'\nGO`,
  '33_go_zero': `PRINT 'x'\nGO 0\nPRINT 'y'\nGO`,
  '34_go_word': `PRINT 'x'\nGO abc\nPRINT 'y'\nGO`,
  '35_go_semicolon': `PRINT 'x'\nGO;\nPRINT 'y'\nGO`,
  '36_connect': `PRINT DB_NAME()\n:connect ${server}\nPRINT DB_NAME()\nGO`,
  '37_missing_file': `PRINT 'a'\nGO\n:r inc/none.sql\nPRINT 'b'\nGO`,
  '38_set_with_equals': `:setvar a = 5\nPRINT '$(a)'\nGO`,
  '39_empty_value': `:setvar a ""\nPRINT '[$(a)]'\nGO`,
  '40_bracket_text': `SELECT 1 AS [a'b]\nGO\nPRINT 'x'\nGO`,
  '41_severity_print': `:on error exit\nRAISERROR('low', 10, 1)\nGO\nRAISERROR('nine', 9, 1)\nGO\nPRINT 'still'\nGO`,
  '42_line_numbers': `PRINT 'a'\nGO\n\n:setvar x 1\n\nSELECT 1/0\nGO`,
};
// What differs on purpose, and why.
const meant = {
  '03': 'nothing runs if a variable is missing', '06': 'the same', 37: 'nothing runs if a file is missing', 38: 'nothing runs after a mistake',
  11: 'the server knows comments inside of comments', 12: 'the server ran the rest of the batch, so it is shown',
  20: 'refused, because it depends on the program which value is meant', 36: 'refused, because it depends on the program which server is meant',
  21: 'a value may be made of others', 22: 'left as it is', 29: 'allowed', 33: 'runs it no times', 34: 'the server refuses it',
};

const folder = mkdtempSync(join(tmpdir(), 'sqlcmd-compare-'));
const run = (exe, args) =>
  new Promise((done) =>
    execFile(exe, args, { cwd: folder, timeout: 20000, env: { ...process.env, CMP_FROM_OUTSIDE: 'outside' } }, (_, out, err) =>
      done(
        (out + err)
          .replace(/\r/g, '')
          .replace(/Msg (\d+), Level.*?Line (\d+)\n/g, 'Msg $1, Line $2: ')
          .split('\n')
          .filter((l) => l.trim() && !l.startsWith('== ') && !l.startsWith('OURS: Connecting'))
          .map((l) => l.trimEnd())
          .join('\n'),
      ),
    ),
  );
try {
  mkdirSync(join(folder, 'inc'));
  for (const [name, text] of Object.entries(files)) writeFileSync(join(folder, 'inc', name), text);
  let same = 0, new_ = 0;
  const all = Object.entries(cases);
  // Some at a time.
  for (let i = 0; i < all.length; i += 6) {
    await Promise.all(
      all.slice(i, i + 6).map(async ([name, text]) => {
        const file = join(folder, name + '.sql');
        writeFileSync(file, 'SET NOCOUNT ON\nGO\n' + text + '\n');
        const [a, b] = await Promise.all([run(theirs, ['-S', server, '-d', 'tempdb', '-W', '-h', '-1', '-i', file]), run(ours, [server, file])]);
        const why = meant[name.slice(0, 2)];
        if (a === b) same++;
        else if (!why) new_++;
        if (a !== b) console.log(`### ${name}: ${why ?? 'NOT EXPECTED'}\n${text}\n--- sqlcmd\n${a}\n--- ours\n${b}\n`);
      }),
    );
  }
  console.log(`${same} of ${all.length} are the same, ${all.length - same - new_} differ on purpose, ${new_} do not.`);
  process.exitCode = new_ ? 1 : 0;
} finally {
  rmSync(folder, { recursive: true });
}
