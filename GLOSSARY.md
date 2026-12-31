# Media Delivery

The media proxy delivers private media on behalf of a **Signing Application**.

## Language

**Signing Application**:
The application that issues a **Signed URL** and decides who receives it, what it authorizes, and when it expires.
_Avoid_: Consumer, client

**Bucket Alias**:
A stable name for a storage bucket, independent of its physical name. Every **Signing Application** is trusted to authorize **Deliveries** from every **Bucket Alias**.

**Raw**:
Media exactly as stored, identified by a **Bucket Alias** and an object name. Replacing the file at that name changes its contents without changing its identity.
_Avoid_: Original, source file

**Image Transformation**:
The re-encoding of the first frame or page of a **Raw** image into a static **Representation** in an explicitly chosen raster format, even when the format stays the same. Width and height bound the result while preserving proportions; a static SVG can render larger than its intrinsic dimensions, but a raster image cannot be enlarged.

**Delivery**:
The choice of a **Raw** file, any requested **Image Transformation**, a **Disposition**, and an optional filename. Two **Deliveries** can present the same **Representation** differently.

**Disposition**:
How a **Representation** is offered to the recipient: inline or as a download. The media type determines the default; a **Signing Application** can require a download for any **Representation** or inline display only for eligible media types.

**Representation**:
A concrete form of a **Raw** file, either unchanged or transformed. A 320-pixel-wide JPEG and a 320-pixel-wide WebP of the same **Raw** image are different **Representations**.

**Signed URL**:
A reusable link that authorizes its holder to request one or more **Deliveries** until it expires, even if the holder loses access to the **Signing Application**. A transfer that starts before expiration may still be interrupted when the link expires.
