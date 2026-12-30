# Use native Cloud CDN Signed URLs for authorization

Cloud CDN must be able to authorize a cache hit without contacting the proxy or the Signing Application. The Signing Application therefore issues [native Cloud CDN Signed URLs](https://docs.cloud.google.com/cdn/docs/using-signed-urls) for either one Delivery or a URL prefix, rather than using a proxy-specific token or an application session. A Signed URL is a reusable bearer credential: revoking application access does not revoke links already issued.
