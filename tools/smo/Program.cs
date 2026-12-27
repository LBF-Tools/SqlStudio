// Development only, never shipped. Lets SMO, the library behind SSMS, script two databases and compares what
// it says. The second one was made with our script of the first, by crates/meta/examples/copy.rs.
// usage: smo <server> <database> <copy of it> [folder for both texts]
using System.Text.RegularExpressions;
using Microsoft.SqlServer.Management.Common;
using Microsoft.SqlServer.Management.Smo;

if (args.Length < 3) { Console.Error.WriteLine("usage: smo <server> <database> <copy> [folder]"); return 2; }
var both = await Task.WhenAll(Task.Run(() => Script(args[0], args[1])), Task.Run(() => Script(args[0], args[2])));
var (from, copy) = (both[0], both[1]);
if (args.Length > 3) {
    Directory.CreateDirectory(args[3]);
    foreach (var (name, all) in new[] { ("original.sql", from), ("copy.sql", copy) })
        File.WriteAllText(Path.Combine(args[3], name), string.Join("\n", all.OrderBy(o => o.Key, StringComparer.Ordinal).Select(o => $"-- {o.Key}\n{o.Value}\n")));
}
int differ = 0;
foreach (var key in from.Keys.Union(copy.Keys).OrderBy(k => k, StringComparer.Ordinal)) {
    var (a, b) = (from.GetValueOrDefault(key), copy.GetValueOrDefault(key));
    if (a == b) continue;
    differ++;
    Console.WriteLine($"DIFFERENT {key}{(a == null ? ": only in the copy" : b == null ? ": missing in the copy" : "")}");
    if (a == null || b == null) continue;
    var (x, y) = (a.Split('\n'), b.Split('\n'));
    foreach (var l in x.Except(y).Take(12)) Console.WriteLine($"   original  {l}");
    foreach (var l in y.Except(x).Take(12)) Console.WriteLine($"   copy      {l}");
    if (!x.Except(y).Any() && !y.Except(x).Any()) Console.WriteLine("   the same lines in another order");
}
Console.WriteLine($"{from.Count} objects, {differ} different");
return differ == 0 && from.Count > 0 ? 0 : 1;

static Dictionary<string, string> Script(string server, string database) {
    var connection = new ServerConnection(server) { LoginSecure = true, EncryptConnection = false, TrustServerCertificate = true };
    var s = new Server(connection);
    var db = s.Databases[database] ?? throw new Exception($"no database {database}");
    var options = new ScriptingOptions {
        DriAll = true, Indexes = true, Triggers = true, ExtendedProperties = true, ScriptDataCompression = true, Statistics = true, Permissions = true,
        FullTextIndexes = true, ColumnStoreIndexes = true, SpatialIndexes = true, XmlIndexes = true, AnsiPadding = true, IncludeHeaders = false,
        NoFileGroup = false, ScriptBatchTerminator = true, OptimizerData = false, ChangeTracking = true, IncludeIfNotExists = false,
    };
    var all = new Dictionary<string, string>();
    void Add(string kind, IEnumerable<IScriptable> objects) {
        foreach (var o in objects) {
            var lines = o.Script(options).Cast<string>().Select(l => Clean(l, database)).ToList();
            // Parts of a table come in the order of their made-up names.
            var text = string.Join("\nGO\n", lines.Take(3).Concat(lines.Skip(3).OrderBy(l => l, StringComparer.Ordinal)));
            all.Add($"{kind} {((SqlSmoObject)o).Urn.GetAttribute("Schema")}.{((SqlSmoObject)o).Urn.GetAttribute("Name")}", text);
        }
    }
    Add("schema", db.Schemas.Cast<Schema>().Where(o => !o.IsSystemObject));
    Add("type", db.UserDefinedDataTypes.Cast<UserDefinedDataType>());
    Add("table type", db.UserDefinedTableTypes.Cast<UserDefinedTableType>());
    Add("partition function", db.PartitionFunctions.Cast<PartitionFunction>());
    Add("partition scheme", db.PartitionSchemes.Cast<PartitionScheme>());
    Add("sequence", db.Sequences.Cast<Sequence>());
    Add("synonym", db.Synonyms.Cast<Synonym>());
    Add("table", db.Tables.Cast<Table>().Where(o => !o.IsSystemObject));
    Add("view", db.Views.Cast<View>().Where(o => !o.IsSystemObject));
    Add("procedure", db.StoredProcedures.Cast<StoredProcedure>().Where(o => !o.IsSystemObject));
    Add("function", db.UserDefinedFunctions.Cast<UserDefinedFunction>().Where(o => !o.IsSystemObject));
    Add("database trigger", db.Triggers.Cast<DatabaseDdlTrigger>().Where(o => !o.IsSystemObject));
    return all;
}

// The names of the databases, and names that the server made up.
static string Clean(string text, string database) =>
    Regex.Replace(text.Replace("\r\n", "\n").Replace(database, "DATABASE"), @"\b([A-Z]{2}__\w*?__)[0-9A-F]{8,16}\b", "$1#");
