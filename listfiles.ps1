git ls-files |
    Where-Object {
        $_ -notmatch '(^graphic/|^LICENSE$|\.svelte-kit/|\.(lock|png|jpg|jpeg|ico|icns|svg|graphite|woff2?|ttf|otf)$|-lock\.json$)' -and
        (Test-Path -LiteralPath $_ -PathType Leaf)
    } |
    ForEach-Object {
        "`n===== $_ =====`n" + (Get-Content -LiteralPath $_ -Raw -Encoding UTF8)
    } |
    Out-File -FilePath passtheaux.txt -Encoding utf8