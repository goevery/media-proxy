# Put Delivery options in the URL path

Cloud CDN [prefix signatures](https://docs.cloud.google.com/cdn/docs/using-signed-urls#use_url_prefixes_for_signed_urls) do not cover ordinary query parameters. We give each Delivery a canonical path containing the Raw file identity, any Image Transformation and the presentation options, reserving the query string for authentication. Encoding object names and custom filenames as unpadded Base64URL costs readability but keeps slashes, dot segments and option delimiters in those names from changing routing or cache identity.
