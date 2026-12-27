// Development only, never shipped. Compares our lexer and splitter with Microsoft's parser.
// usage: oracle <our dump exe> <file.sql>...
using System.Diagnostics; using System.Text; using Microsoft.SqlServer.TransactSql.ScriptDom;
foreach (var f in args.Skip(1)) {
  var sql = new UTF8Encoding(false).GetString(File.ReadAllBytes(f)).TrimStart('\uFEFF'); var tmp = Path.GetTempFileName(); File.WriteAllText(tmp, sql, new UTF8Encoding(false));
  var ours = Process.Start(new ProcessStartInfo(args[0], $"\"{tmp}\"") { RedirectStandardOutput = true, StandardOutputEncoding = Encoding.UTF8 })!; var outp = ours.StandardOutput.ReadToEnd().Split('\n', StringSplitOptions.RemoveEmptyEntries);
  var map = new int[Encoding.UTF8.GetByteCount(sql) + 1]; { int b = 0; for (int i = 0; i < sql.Length;) { int n = char.IsSurrogatePair(sql, i) ? 2 : 1; int len = Encoding.UTF8.GetByteCount(sql.AsSpan(i, n)); map[b] = i; b += len; i += n; } map[b] = sql.Length; }
  var mineT = outp.Where(l => l[0] == 'T').Select(l => l.Split(' ')).Select(p => (map[int.Parse(p[1])], map[int.Parse(p[2])])).ToHashSet();
  var mineS = outp.Where(l => l[0] == 'S').Select(l => map[int.Parse(l.Split(' ')[1])]).ToHashSet();
  var parser = new TSql180Parser(true); var frag = parser.Parse(new StringReader(sql), out var errors);
  var refT = frag.ScriptTokenStream.Where(t => t.TokenType is not (TSqlTokenType.WhiteSpace or TSqlTokenType.EndOfFile)).Select(t => (t.Offset, t.Offset + t.Text.Length)).ToList();
  var v = new Starts(); frag.Accept(v); var refS = v.At;
  var missT = refT.Where(t => !mineT.Contains(t)).ToList(); var missS = refS.Where(s => !mineS.Contains(s)).OrderBy(x => x).ToList(); var extraS = mineS.Where(s => !refS.Contains(s)).OrderBy(x => x).ToList();
  string Show(int o) => sql.Substring(o, Math.Min(46, sql.Length - o)).Replace("\r", "").Replace("\n", "⏎");
  Console.WriteLine($"{Path.GetFileName(f)}: parse errors {errors.Count}; tokens {refT.Count}, differ {missT.Count}; statements {refS.Count}, missed {missS.Count}, extra {extraS.Count}");
  foreach (var g in missT.Take(3)) Console.WriteLine($"   token   {Show(g.Item1)}"); foreach (var s in missS.Take(4)) Console.WriteLine($"   missed  {Show(s)}");
  foreach (var g in extraS.GroupBy(s => new string(sql.Skip(s).TakeWhile(char.IsLetter).ToArray()).ToUpper()).OrderByDescending(g => g.Count()).Take(6)) Console.WriteLine($"   extra   {g.Key} x{g.Count()}: {Show(g.First())}");
  // Operators are one token here and several in ScriptDom, so ignore those.
  Console.WriteLine($"   token differences that are not operators: {missT.Count(t => !"<>=!+-*/%&|^:".Contains(sql[t.Item1]) || sql.AsSpan(t.Item1).StartsWith("--"))}");
  string Before(int o) => sql.Substring(Math.Max(0, o - 70), Math.Min(70, o)).Replace("\r", "").Replace("\n", "~").Replace("    ", " ").Replace("  ", " ");
  foreach (var x in extraS.Where(x => char.IsLetter(sql[x]) && !System.Text.RegularExpressions.Regex.IsMatch(sql.Substring(x, 5), "^(END|ELSE|BEGIN)", System.Text.RegularExpressions.RegexOptions.IgnoreCase)).Take(5)) Console.WriteLine($"   EXTRA  {Before(x)} >>> {Show(x)[..Math.Min(26, Show(x).Length)]}");
  foreach (var x in missS.Take(3)) Console.WriteLine($"   MISSED {Before(x)} >>> {Show(x)[..Math.Min(26, Show(x).Length)]}");
  // Whole statements, as "run current statement" cuts them. The final semicolon may differ.
  var mineW = outp.Where(l => l[0] == 'W').Select(l => l.Split(' ')).Select(p => (map[int.Parse(p[1])], sql[..map[int.Parse(p[2])]].TrimEnd(';', ' ', '\r', '\n', '\t').Length)).ToHashSet();
  var refW = ((TSqlScript)frag).Batches.SelectMany(b => b.Statements).Select(s => (s.StartOffset, sql[..(s.StartOffset + s.FragmentLength)].TrimEnd(';', ' ', '\r', '\n', '\t').Length)).ToList();
  var missW = refW.Where(w => !mineW.Contains(w)).ToList();
  Console.WriteLine($"   whole statements {refW.Count}, ours {mineW.Count}, differ {missW.Count}");
  foreach (var w in missW.Take(4)) Console.WriteLine($"   WHOLE {Show(w.Item1)} ... {Show(Math.Max(0, w.Item2 - 40))}");
  File.Delete(tmp);
}
class Starts : TSqlFragmentVisitor { public HashSet<int> At = []; public override void Visit(TSqlStatement s) => At.Add(s.StartOffset); }
