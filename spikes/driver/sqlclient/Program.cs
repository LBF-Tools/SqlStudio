// Comparison baseline: same query, values stored by column. usage: sqlclient <server> read|messages [sql]
using System.Diagnostics; using System.Data; using Microsoft.Data.SqlClient;
using var c = new SqlConnection($"Server={args[0]};Database=tempdb;Integrated Security=true;TrustServerCertificate=true;Encrypt=Optional;Connect Timeout=60"); c.Open();
var t = Stopwatch.StartNew();
if (args[1] == "messages") {
  c.FireInfoMessageEventOnUserErrors = true; c.InfoMessage += (_, e) => Console.WriteLine($"{t.ElapsedMilliseconds,6} ms  {e.Message}");
  using var m = new SqlCommand("CREATE PROCEDURE #slow AS SET NOCOUNT ON; RAISERROR('step 1',0,1) WITH NOWAIT; WAITFOR DELAY '00:00:02'; RAISERROR('step 2',0,1) WITH NOWAIT; WAITFOR DELAY '00:00:02';", c); m.ExecuteNonQuery();
  t.Restart(); m.CommandText = "EXEC #slow"; m.ExecuteNonQuery(); Console.WriteLine($"{t.ElapsedMilliseconds,6} ms  end"); return;
}
using var cmd = new SqlCommand(args[2], c) { CommandTimeout = 0 }; using var r = cmd.ExecuteReader(CommandBehavior.SequentialAccess);
var ints = new List<long>(); var dbl = new List<double>(); var dec = new List<decimal>(); var ends = new List<long>(); var text = new MemoryStream(); var buf = new char[8000]; long nulls = 0, rows = 0; double first = 0;
var ty = Enumerable.Range(0, r.FieldCount).Select(r.GetFieldType).ToArray();
while (r.Read()) { if (rows++ == 0) first = t.Elapsed.TotalMilliseconds;
  for (int i = 0; i < ty.Length; i++) { if (r.IsDBNull(i)) { nulls++; continue; }
    if (ty[i] == typeof(int)) ints.Add(r.GetInt32(i)); else if (ty[i] == typeof(long)) ints.Add(r.GetInt64(i)); else if (ty[i] == typeof(double)) dbl.Add(r.GetDouble(i)); else if (ty[i] == typeof(decimal)) dec.Add(r.GetDecimal(i)); else if (ty[i] == typeof(DateTime)) ints.Add(r.GetDateTime(i).Ticks);
    else if (ty[i] == typeof(string)) { var n = (int)r.GetChars(i, 0, buf, 0, buf.Length); text.Write(System.Runtime.InteropServices.MemoryMarshal.AsBytes(buf.AsSpan(0, n))); ends.Add(text.Length); } else r.GetValue(i); } }
Console.WriteLine($"SqlClient  rows={rows} first={first:F1} ms total={t.ElapsedMilliseconds} ms text={text.Length >> 20} MB nulls={nulls}");
