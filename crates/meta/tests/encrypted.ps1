# Fills the table dbo.Secret of a test database with values that really are encrypted.
# The key only exists in here: nothing goes into the certificates of whoever runs it.
# With "read", what comes out again is written down, decrypted, by a program with the key.
param([string] $Database, [string] $KeyFile, [string] $What)
$ErrorActionPreference = 'Stop'
Add-Type -ReferencedAssemblies System.Data, System.Xml -TypeDefinition @'
using System; using System.Collections.Generic; using System.Data.SqlClient; using System.Security.Cryptography;
public class TestKeys : SqlColumnEncryptionKeyStoreProvider {
    readonly RSACryptoServiceProvider rsa = new RSACryptoServiceProvider(2048) { PersistKeyInCsp = false };
    public string Xml { get { return rsa.ToXmlString(true); } set { rsa.FromXmlString(value); } }
    public override byte[] DecryptColumnEncryptionKey(string path, string algorithm, byte[] key) { return rsa.Decrypt(key, true); }
    public override byte[] EncryptColumnEncryptionKey(string path, string algorithm, byte[] key) { return rsa.Encrypt(key, true); }
    public void Register() {
        SqlConnection.RegisterColumnEncryptionKeyStoreProviders(new Dictionary<string, SqlColumnEncryptionKeyStoreProvider> { { "SQLSTUDIO_TEST", this } });
    }
}
'@
$keys = New-Object TestKeys
if ($What -eq 'read') { $keys.Xml = [IO.File]::ReadAllText($KeyFile) } else { [IO.File]::WriteAllText($KeyFile, $keys.Xml) }
$keys.Register()

$b = New-Object System.Data.SqlClient.SqlConnectionStringBuilder
$b['Data Source'] = if ($env:TEST_SQL_SERVER) { $env:TEST_SQL_SERVER } else { '(localdb)\SqlStudioDev' }
$b['Initial Catalog'] = $Database
$b['Column Encryption Setting'] = 'Enabled'
$b['Connect Timeout'] = 60
$b['Pooling'] = $false
if ($env:TEST_SQL_USER) { $b['User ID'] = $env:TEST_SQL_USER; $b['Password'] = $env:TEST_SQL_PASSWORD } else { $b['Integrated Security'] = $true }
$c = New-Object System.Data.SqlClient.SqlConnection $b.ConnectionString
$c.Open()
$q = $c.CreateCommand()
if ($What -eq 'read') {
    $q.CommandText = 'SELECT Id, Name, Ssn, Pay, Note FROM dbo.Secret ORDER BY Id'
    $r = $q.ExecuteReader()
    while ($r.Read()) {
        $row = 0..4 | ForEach-Object { if ($r.IsDBNull($_)) { 'NULL' } else { [Convert]::ToString($r.GetValue($_), [Globalization.CultureInfo]::InvariantCulture) } }
        $row -join '|'
    }
    $c.Close(); return
}
$key = New-Object byte[] 32
[Security.Cryptography.RandomNumberGenerator]::Create().GetBytes($key)
$value = '0x' + [BitConverter]::ToString($keys.EncryptColumnEncryptionKey('test', 'RSA_OAEP', $key)).Replace('-', '')
$with = "ENCRYPTED WITH (COLUMN_ENCRYPTION_KEY = RealKey, ALGORITHM = 'AEAD_AES_256_CBC_HMAC_SHA_256', ENCRYPTION_TYPE = "
foreach ($sql in @(
    "CREATE COLUMN MASTER KEY RealMaster WITH (KEY_STORE_PROVIDER_NAME = N'SQLSTUDIO_TEST', KEY_PATH = N'test')",
    "CREATE COLUMN ENCRYPTION KEY RealKey WITH VALUES (COLUMN_MASTER_KEY = RealMaster, ALGORITHM = 'RSA_OAEP', ENCRYPTED_VALUE = $value)",
    "CREATE TABLE dbo.Secret (Id int NOT NULL CONSTRAINT PK_Secret PRIMARY KEY, Name nvarchar(20) NULL, Ssn char(11) COLLATE Latin1_General_BIN2 $with DETERMINISTIC) NOT NULL, Pay decimal(9, 2) $with RANDOMIZED) NULL, Note nvarchar(max) COLLATE Latin1_General_BIN2 $with RANDOMIZED) NULL)"
)) { $q.CommandText = $sql; [void] $q.ExecuteNonQuery() }
$q.CommandText = 'INSERT dbo.Secret (Id, Name, Ssn, Pay, Note) VALUES (@Id, @Name, @Ssn, @Pay, @Note)'
[void] $q.Parameters.Add('@Id', [Data.SqlDbType] 'Int'); [void] $q.Parameters.Add('@Name', [Data.SqlDbType] 'NVarChar', 20)
[void] $q.Parameters.Add('@Ssn', [Data.SqlDbType] 'Char', 11); $p = $q.Parameters.Add('@Pay', [Data.SqlDbType] 'Decimal'); $p.Precision = 9; $p.Scale = 2
[void] $q.Parameters.Add('@Note', [Data.SqlDbType] 'NVarChar', -1)
foreach ($row in @((1, 'Ann', '111-11-1111', [decimal] 1234.5, 'first'), (2, 'Bob', '222-22-2222', [DBNull]::Value, ('long ' * 5000)), (3, 'Cid', '111-11-1111', [decimal] 0, [DBNull]::Value))) {
    0..4 | ForEach-Object { $q.Parameters[$_].Value = $row[$_] }
    [void] $q.ExecuteNonQuery()
}
$c.Close()
