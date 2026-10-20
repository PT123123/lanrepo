# Minimal DNS-SD advertiser for the LAN repository. It answers mDNS queries for
# _obtainapk._tcp.local while the HTTP server is running.
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)][string]$Address,
    [Parameter(Mandatory = $true)][int]$Port
)

$ErrorActionPreference = 'Stop'

function Get-DnsNameBytes([string]$Name) {
    $stream = [IO.MemoryStream]::new()
    foreach ($label in $Name.TrimEnd('.').Split('.')) {
        $bytes = [Text.Encoding]::UTF8.GetBytes($label)
        $stream.WriteByte([byte]$bytes.Length)
        $stream.Write($bytes, 0, $bytes.Length)
    }
    $stream.WriteByte(0)
    return ,$stream.ToArray()
}

function Get-U16([int]$Value) {
    return ,([byte[]]@((($Value -shr 8) -band 255), ($Value -band 255)))
}

function Get-U32([long]$Value) {
    return ,([byte[]]@(
        (($Value -shr 24) -band 255),
        (($Value -shr 16) -band 255),
        (($Value -shr 8) -band 255),
        ($Value -band 255)
    ))
}

function New-Record([string]$Name, [int]$Type, [byte[]]$Data) {
    $record = [Collections.Generic.List[byte]]::new()
    $record.AddRange([byte[]](Get-DnsNameBytes $Name))
    $record.AddRange([byte[]](Get-U16 $Type))
    $record.AddRange([byte[]](Get-U16 1)) # IN class, cache-flush bit clear
    $record.AddRange([byte[]](Get-U32 120))
    $record.AddRange([byte[]](Get-U16 $Data.Length))
    $record.AddRange($Data)
    return ,$record.ToArray()
}

$serviceType = '_obtainapk._tcp.local'
$instance = "lanpub-$env:COMPUTERNAME._obtainapk._tcp.local"
$hostName = "lanrepo-$env:COMPUTERNAME.local"
$instanceBytes = [byte[]](Get-DnsNameBytes $instance)
$hostBytes = [byte[]](Get-DnsNameBytes $hostName)
$srv = [Collections.Generic.List[byte]]::new()
$srv.AddRange([byte[]](Get-U16 0))
$srv.AddRange([byte[]](Get-U16 0))
$srv.AddRange([byte[]](Get-U16 $Port))
$srv.AddRange($hostBytes)
$txtValue = [Text.Encoding]::ASCII.GetBytes('path=/')
$txt = [byte[]]@($txtValue.Length) + $txtValue
$records = @(
    (New-Record $serviceType 12 $instanceBytes),
    (New-Record $instance 33 $srv.ToArray()),
    (New-Record $instance 16 $txt),
    (New-Record $hostName 1 ([Net.IPAddress]::Parse($Address).GetAddressBytes()))
)

$udp = [Net.Sockets.UdpClient]::new()
$udp.Client.SetSocketOption(
    [Net.Sockets.SocketOptionLevel]::Socket,
    [Net.Sockets.SocketOptionName]::ReuseAddress,
    $true
)
$udp.Client.Bind([Net.IPEndPoint]::new([Net.IPAddress]::Any, 5353))
$group = [Net.IPAddress]::Parse('224.0.0.251')
$udp.JoinMulticastGroup($group, [Net.IPAddress]::Parse($Address))
$udp.Ttl = 255
$destination = [Net.IPEndPoint]::new($group, 5353)

try {
    while ($true) {
        $remote = [Net.IPEndPoint]::new([Net.IPAddress]::Any, 0)
        $query = $udp.Receive([ref]$remote)
        Write-Verbose "DNS-SD query from $remote ($($query.Length) bytes)"
        if ($query.Length -lt 17) { continue }
        $offset = 12
        $labels = [Collections.Generic.List[string]]::new()
        while ($offset -lt $query.Length -and $query[$offset] -ne 0) {
            $length = [int]$query[$offset]
            if (($length -band 0xC0) -ne 0 -or $offset + 1 + $length -ge $query.Length) { break }
            $labels.Add([Text.Encoding]::UTF8.GetString($query, $offset + 1, $length))
            $offset += $length + 1
        }
        if ($labels.Count -eq 0 -or $offset + 4 -ge $query.Length) { continue }
        $questionName = ($labels -join '.').ToLowerInvariant()
        Write-Verbose "Question name: $questionName"
        if ($questionName -ne $serviceType -and
            $questionName -ne $instance.ToLowerInvariant() -and
            $questionName -ne $hostName.ToLowerInvariant()) { continue }

        $questionEnd = $offset + 5
        $questionClass = ([int]$query[$offset + 3] -shl 8) -bor [int]$query[$offset + 4]
        $replyTo = $destination
        if (($questionClass -band 0x8000) -ne 0) { $replyTo = $remote }
        $packet = [Collections.Generic.List[byte]]::new()
        $packet.AddRange([byte[]]@(0, 0, 0x84, 0, 0, 1, 0, 4, 0, 0, 0, 0))
        $packet.AddRange([byte[]]$query[12..($questionEnd - 1)])
        foreach ($record in $records) { $packet.AddRange([byte[]]$record) }
        $bytes = $packet.ToArray()
        [void]$udp.Send($bytes, $bytes.Length, $replyTo)
        Write-Verbose "Answered $questionName with $($bytes.Length) bytes"
    }
} finally {
    $udp.Dispose()
}
