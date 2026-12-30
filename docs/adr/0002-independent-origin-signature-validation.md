# Validate Signed URLs independently at the origin

[Enabling Cloud CDN signing does not block unsigned requests](https://docs.cloud.google.com/cdn/docs/using-signed-urls#security_considerations) from reaching the origin. The proxy must independently verify the signature, expiration, public hostname and scope of every media request it receives against the actual Delivery before reading storage. This requires distributing signing keys to the proxy, but neither a trusted network path nor a forwarded URL header alone proves authorization.
