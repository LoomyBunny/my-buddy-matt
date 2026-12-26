# Rate limits, terms, and licensing for artist photos and album art

**Research date:** 2026-12-23  
**Purpose:** document how a self-hosted personal music library can fetch artist photos and album art respectfully, with particular attention to rate limits, terms of service, caching, licensing, and attribution.

## Scope and method

This report uses official service documentation, policies, license texts, and Internet standards as primary sources. Documentation pages were fetched for research only; no service API was called and no image was downloaded for testing. The service excluded by the requester was not contacted. Numerical limits and policies can change, so the linked current documentation should be rechecked before implementation.

This is a technical research summary, **not legal advice**. A public API or image host does not necessarily own or license the images it serves. Each asset's own license and any non-copyright restrictions must be checked separately.

## Executive summary

- **Wikimedia Action API and REST API:** new global per-minute limits introduced in 2026 apply across Wikimedia projects. A compliant User-Agent alone gives an unauthenticated bot **200 requests/minute**; an unidentified client gets **10 requests/minute**; an authenticated established editor gets **2,000 requests/minute**. These are not daily quotas. Additional Action API rules, RESTBase-associated `/api/` REST robot rules, and media-download rules also apply where relevant, so the lowest applicable limit wins.
- **Wikimedia media files:** the robot policy separately limits downloads from `upload.wikimedia.org` to **2 concurrent requests** and **25 Mbps**, measured over 10-second intervals. Use originals or standard thumbnail sizes only, and prefer thumbnails.
- **Cover Art Archive (CAA):** its documentation says there are currently no rate-limiting rules but publishes **no numerical request, concurrency, or daily quota**. Some endpoint sections nevertheless list 503 for exceeding a rate limit, so “no published rules” is not permission to flood the service. CAA says **all images are copyrighted by their respective owners**; its JSON has no structured license field, and no blanket commercial-reuse grant was found.
- **REST terminology matters:** current per-wiki Core REST (`/w/rest.php/v1`) shares the global Wikimedia per-minute table with Action API; no Core-REST-specific numerical quota was found. Different concurrency numbers in the robot policy apply to RESTBase-associated `/api/` REST examples and must not be transferred to Core REST. The old `api.wikimedia.org` **500/hour anonymous** and **5,000/hour authenticated** figures are explicitly historical.
- **Identification:** Wikimedia requires a meaningful, descriptive User-Agent with contact information. Do not use a browser, cURL, Python, or other generic default identity. Internet Archive also requires a descriptive bot User-Agent.
- **Licensing:** there is no blanket “Wikimedia images are public domain” rule. Commons files are individually licensed, commonly under CC BY, CC BY-SA, another free license, public-domain status, or a CC0 dedication. Wikipedia can also host local non-free/fair-use images; an image returned by an API is not thereby cleared for reuse.
- **Attribution:** retain and display the creator, title where supplied, source/file page, exact license and version, license link, copyright and other supplied notices, and any modifications. CC BY-SA also imposes ShareAlike on shared adaptations. Public-domain attribution is generally courteous rather than legally required, but provenance should still be retained.
- **Application default:** make fetching explicitly user-initiated, cache downloaded bytes and license metadata locally, serve the local copy rather than hotlinking, coalesce duplicate requests, use low concurrency, honor `Retry-After`, and never automatically crawl an entire library in the background. This matches the repository's offline-first rule in [ADR-0004](../adr/0004-no-outbound-calls-without-user-request.md).

## At-a-glance limits

| Source / channel | Official limit or guidance | Important qualification |
|---|---|---|
| Wikimedia Action API + REST APIs, unidentified | **10 req/min** | Global across Wikimedia projects; per client identity, not a daily allowance. |
| Wikimedia Action API + REST APIs, compliant User-Agent only | **200 req/min** | Unauthenticated bot; short bursts are contemplated, but robot-policy concurrency/rate rules still apply. |
| Wikimedia Action API + REST APIs, authenticated new/few-edit user | **200 req/min** | Authentication alone does not necessarily raise the limit. |
| Wikimedia Action API + REST APIs, authenticated established editor | **2,000 req/min** | New/few-edit accounts remain at 200 req/min. |
| Wikimedia Action API + REST APIs, extended rights / approved bots / WMCS / known exempt clients | **Exempt from these API limits** | Operational limits and robot policy still apply. |
| Wikimedia Action API robot guidance | Unauthenticated: **1 concurrent**, **below 5 req/s**. Authenticated: **3 concurrent**, **10 req/s**. | Also wait **5 s** after a request that took over **1 s** to serve; batch where supported. Apply together with the per-minute cap. |
| RESTBase-associated `/api/` REST robot guidance—not current `/w/rest.php/v1` Core REST | Unauthenticated: **3 concurrent**, **below 5 req/s**. Authenticated: **10 req/s**. | Apply together with the per-minute cap only to the documented `/api/` REST path. No numerical Core-REST-specific quota was found. |
| Wikimedia media downloads | **2 concurrent**, **25 Mbps** over 10-second intervals | Use originals or standard thumbnails only; prefer thumbnails. |
| Cover Art Archive | **No numerical quota published**; docs say “There are currently no rate limiting rules in place” | No req/s, req/day, or concurrency number is supplied. Some endpoints list 503 for rate limiting; do not treat this as unlimited usage or import the separate MusicBrainz Web Service quota. |
| Separate MusicBrainz Web Service `/ws/2/` metadata API, if also used | **Never more than 1 call/second** per client application | This is a different service from CAA and does not govern CAA image requests or image copyright. |

**No requests/day quota is published for the Wikimedia categories above or for CAA.** Multiplying a per-minute limit by 1,440 would not create a daily allowance: the limits are per-minute, global across projects, subject to change, and constrained by separate concurrency, bandwidth, robot, and operational rules. The historical `api.wikimedia.org` hourly figures discussed below are not current general quotas.

## 1. Wikimedia Commons / Wikipedia Action API

### 1.1 Terms of service and rate limits

The [Wikimedia Foundation Terms of Use, §12 “API Terms”](https://foundation.wikimedia.org/wiki/Policy:Terms_of_Use#12._API_Terms) says:

> “By using our APIs, you agree to abide by all applicable policies governing the use of the APIs, which include but are not limited to the User-Agent Policy, the Robot Policy, and the API:Etiquette … which are incorporated into these Terms of Use by reference.”

The [API Usage Guidelines, §1 “API”](https://foundation.wikimedia.org/wiki/Policy:Wikimedia_Foundation_API_Usage_Guidelines#API) require operators to:

> “1. Follow the User-Agent policy and otherwise correctly label user agents;
> 2. Follow rate limiting requests (e.g., throttling notification) you may receive;
> 3. Follow the requirements of the content licenses when republishing downloaded or cached data; and
> 4. Follow the robot policy if your software is automatically consuming content at a large scale.”

They prohibit service-degrading concurrency, high-rate spikes, rotating User-Agents to hide excessive use, and high traffic that blocks others. The policy also warns that numerical endpoint limits may change.

The current [global rate-limit table](https://mediawiki.org/wiki/Wikimedia_APIs/Rate_limits#Limits), last edited on 2026-11-08, is:

| Client group | Limit |
|---|---:|
| Unidentified (nothing other than IP) | **10 req/min** |
| Unauthenticated browser | **200 req/min** |
| User-Agent only, compliant unauthenticated bot | **200 req/min** |
| Third-party MediaWiki wiki / InstantCommons | **200 req/min** |
| Authenticated new or few-edit user | **200 req/min** |
| Authenticated established editor | **2,000 req/min** |
| Extended global rights, approved bot accounts, WMCS, known exempt clients | Exempt from these API limits, but still subject to operational limits and robot policy |

The documentation explicitly says these limits are **new in 2026, experimental, and subject to change**. They are enforced per minute and per user across Action and REST APIs. The [FAQ](https://mediawiki.org/wiki/Wikimedia_APIs/Rate_limits/FAQ) confirms that request-based limits are global across all Wikimedia projects.

The older general statement in [Action API etiquette](https://mediawiki.org/wiki/API:Etiquette#Request_limit) that there is “no hard speed limit on read requests” must **not** be read in isolation: the same page now links to the 2026 global API limits. For an app, apply the global per-minute cap and the more specific [robot policy](https://wikitech.wikimedia.org/wiki/Robot_policy#Action_API_rules) (last edited 2026-03-16):

- Unauthenticated Action API: **1 request at a time**, below **5 requests/second** overall.
- Authenticated Action API: concurrency **3**, up to **10 requests/second**.
- If a request takes more than **1 second** to serve, wait **5 seconds** before another.
- Use batch requests where supported and avoid expensive endpoints.

For 429 or 503 responses, honor `Retry-After`. The global rate-limit documentation says that if the header is absent, wait **at least 5 seconds** or use exponential backoff.

### 1.2 User-Agent policy

The [Wikimedia User-Agent Policy](https://foundation.wikimedia.org/wiki/Policy:Wikimedia_Foundation_User-Agent_Policy) requires a descriptive identity and contact route. It warns:

> “Scripts should use an informative User-Agent string with contact information, or they may be blocked without notice.”

Its generic format is:

```text
<client name>/<version> (<contact information>) <library/framework name>/<version>
```

For this app, use a real project URL and a real operator email, wiki user, or other maintained contact, for example:

```text
MyBuddyMatt/<app-version> (<project-URL>; <operator-contact>) <http-library>/<version>
```

The angle-bracket fields above are placeholders, not values to ship literally. The policy asks automated agents to consider including `bot`, says not to copy a browser User-Agent, and says generic agents such as `curl`, `lwp`, and `Python-urllib` should not be used. Non-descriptive defaults such as `python-requests/x` may be blocked. Browser JavaScript that cannot set User-Agent should use `Api-User-Agent`.

### 1.3 Etiquette for bulk metadata and image fetching

The [Action API etiquette](https://mediawiki.org/wiki/API:Etiquette) and [robot policy](https://wikitech.wikimedia.org/wiki/Robot_policy) support the following implementation rules:

1. **Consider dumps first.** For significant automated consumption, check whether Wikimedia dumps or another offline collection is more efficient than live requests. This is useful for wiki text/metadata, but [Commons: Dumps and backups](https://commons.wikimedia.org/wiki/Commons:Dumps_and_backups#Media_files) says there have been **no public media-file dumps since about 2013** (statement current as of 2024), so do not assume a bulk-image dump exists.
2. **Serialize Action API reads by default.** Wait for one request to finish before starting another. Batch titles with `|`, use generators, and avoid one request per result where a combined query is supported.
3. **Use `maxlag` for non-interactive work.** The [maxlag manual](https://www.mediawiki.org/wiki/Manual:Maxlag_parameter) recommends **`maxlag=5` seconds** for Wikimedia wikis as an appropriate non-aggressive value; lower values are nicer. If a lag error occurs, pause for **at least 5 seconds**, honor its `Retry-After`, and avoid a busy loop.
4. **Cache.** The etiquette page explicitly says to cache data that can be cached “so you don't request the same data over and over again.” Use GET for reads where possible and `Accept-Encoding: gzip` for API responses. Gzip is unnecessary for already-compressed image/video media.
5. **Limit expensive metadata.** `prop=imageinfo&iiprop=extmetadata` is documented as expensive; request only a few results at a time and only the fields needed. `iiextmetadatafilter` can limit returned keys.
6. **Download media conservatively.** For `upload.wikimedia.org`, keep total concurrency at **2 or fewer** and total download speed at **25 Mbps or less**, measured over 10-second intervals. Prefer thumbnails over originals.
7. **Use standard thumbnail sizes.** Current production widths are **20, 40, 60, 120, 250, 330, 500, 960, 1280, 1920, and 3840 px**. Direct non-standard thumbnail requests may be rejected; the [thumbnail-size documentation](https://mediawiki.org/wiki/Common_thumbnail_sizes) recommends the Imageinfo API or these standard sizes.
8. **Prefer a local copy over hotlinking.** [Commons technical reuse guidance](https://commons.wikimedia.org/wiki/Commons:Reusing_content_outside_Wikimedia/technical) says hotlinking is allowed but not generally recommended, and “In general, it is recommended to download files for reuse.” It also says Wikimedia generally does not allow “hot spider” services that redirect each user search to Wikimedia; outside reusers should copy content one item at a time or contact the Foundation about a live feed.
9. **Back off.** Honor `Retry-After`; otherwise use exponential backoff. Do not rotate IPs, accounts, or User-Agents to evade a limit.

### 1.4 Searching for artist photos by name

Yes. The Action API `list=search` module performs full-text/title search, and `srnamespace=6` restricts results to the **File** namespace on Commons. The [API:Search documentation](https://www.mediawiki.org/wiki/API:Search) allows 1–500 results per page (default 10) and continuation with `sroffset`.

An illustrative query—**documentation only; not executed for this report**—is:

```text
https://commons.wikimedia.org/w/api.php
  ?action=query
  &format=json
  &list=search
  &srsearch="Artist Name"
  &srnamespace=6
  &srlimit=10
```

For a known file title, [API:Imageinfo](https://www.mediawiki.org/wiki/API:Imageinfo) can return the file URL, description-page URL, a standard-sized thumbnail, and license/creator metadata:

```text
action=query&format=json&prop=imageinfo
&titles=File:Exact_filename.jpg
&iiprop=url|extmetadata
&iiurlwidth=500
```

The [Commons machine-readable metadata guide](https://commons.wikimedia.org/wiki/Commons:Machine-readable_data#MediaWiki_API) identifies fields including `Artist`, `Credit`, `LicenseShortName`, `LicenseUrl`, `UsageTerms`, and `AttributionRequired`. These values can be HTML-formatted and incomplete; sanitize them before display and verify the file description page. Credit the original creator, not necessarily the uploader.

A name search is **not entity resolution**: similarly named artists, albums, photographers, and unrelated files can match. Require human confirmation or start from a verified Wikipedia/Wikidata artist identity and its exact lead-image file title. Do not automatically choose the first search result.

### 1.5 Commons licensing

[Commons:Licensing](https://commons.wikimedia.org/wiki/Commons:Licensing) is explicit:

> “Wikimedia Commons only accepts free content”

and requires republication/distribution, derivatives, and commercial use to be allowed for copyrighted material. It also states:

> “Wikimedia Commons does not accept fair use justifications… Media licensed exclusively under non-commercial only licenses (like CC BY-NC-SA) are not accepted either.”

That is a rule for what Commons accepts, not a warranty that every file is correctly licensed or that every reuse is lawful. The [reuse guide](https://commons.wikimedia.org/wiki/Commons:Reusing_content_outside_Wikimedia) says the Foundation provides **no warranty** regarding copyright status or licensing correctness and tells reusers to verify each image.

| Asset marking | Practical meaning for this app |
|---|---|
| Public domain | Copyright attribution is generally not required, but status is jurisdiction-dependent and source/creator provenance should still be retained. Moral, personality, privacy, trademark, and other non-copyright rights can still matter. |
| CC0 | Attribution is not required by the CC0 terms, but provenance is recommended. CC0 is a public-domain dedication with a fallback license, not the same thing as a Public Domain Mark or a warranty that no other rights exist. |
| CC BY (exact version varies) | Sharing and adaptation, including commercial use, are allowed under the license. Give appropriate credit, identify/link the license, retain supplied notices, and indicate changes. |
| CC BY-SA (exact version varies) | CC BY obligations plus ShareAlike: shared adaptations must use the same or a compatible license as required by the exact license version. |
| GFDL, GPL/LGPL, Free Art License, others | Additional license-specific duties can apply. Read the actual file page and full license; do not reduce every asset to “CC.” |
| Multi-licensed | The reuser may choose an offered license whose terms fit the intended use; record which one was chosen. |

The [Commons license summary](https://commons.wikimedia.org/wiki/Commons:Reusing_content_outside_Wikimedia/licenses) states that CC BY and CC BY-SA allow copying, distribution, display, performance, and derivatives **even commercially**, subject to their conditions. [CC0 §3](https://creativecommons.org/publicdomain/zero/1.0/legalcode.en#fallback) supplies a public-license fallback if the waiver is ineffective, while [CC0 §4](https://creativecommons.org/publicdomain/zero/1.0/legalcode.en#limitations) disclaims trademark/patent rights, warranties, and responsibility for clearing other people's rights. The [Public Domain Mark](https://creativecommons.org/publicdomain/mark/1.0/) merely identifies a work as free of known copyright restrictions; it is not a license or a worldwide warranty.

Artist photos need an additional warning: copyright permission from the photographer does not necessarily clear the depicted person's publicity, privacy, or personality rights. The [Commons guidance on identifiable people](https://commons.wikimedia.org/wiki/Commons:Photographs_of_identifiable_people#Other_image_sources) says:

> “A free image licence only covers the photographer's rights and says nothing about the subject.”

This matters especially if the app is distributed, used to promote something, or made available to people beyond a strictly private local display.

### 1.6 Required attribution and provenance

For CC assets, Creative Commons recommends **TASL: Title, Author, Source, License** in its [attribution guide](https://wiki.creativecommons.org/wiki/Recommended_practices_for_attribution). The exact legal code controls. For example, [CC BY-SA 4.0 §3(a)](https://creativecommons.org/licenses/by-sa/4.0/legalcode.en#s3a1) requires retention of supplied creator/attribution-party identification, copyright notice, license notice, warranty-disclaimer notice, and a URI/hyperlink where reasonably practicable; it also requires indicating modifications and linking or supplying the license. Section 3(a)(2) allows attribution reasonable to the medium and context, including a link to a resource containing the required information. [Section 3(b)](https://creativecommons.org/licenses/by-sa/4.0/legalcode.en#s3b) contains the ShareAlike conditions.

A robust local record and visible credit should therefore include:

- exact file title and canonical Commons file-description URL;
- original creator and any designated attribution parties (not just the uploader);
- copyright notice and requested credit line, where supplied;
- exact license name, version, and license URL;
- source/original-work URL where different from Commons;
- modifications made by the app (including cropping or other adaptation, if applicable);
- the license chosen for a multi-licensed work and any ShareAlike notice for an adaptation;
- retrieval timestamp and the metadata snapshot used to make the licensing decision.

Do not put attribution only in EXIF/metadata or alt text. Creative Commons warns that metadata-only attribution is usually insufficient because users may never see it; provide a visible credit or a reasonably linked credits page.

### 1.7 Wikipedia text and locally hosted images are separate

The [Terms of Use §7](https://foundation.wikimedia.org/wiki/Policy:Terms_of_Use#7._Licensing_of_Content) says reuse is welcome except for fair-use or similar material, and:

> “Any reuse must comply with the underlying license(s).”

For Wikipedia text, §7 permits attribution through a link/URL to the reused page (whose history lists contributors), an equivalent stable licensed copy, or a list of authors. Modifications/additions must be under CC BY-SA 4.0 or later where that license applies, changes must be indicated, and each distributed copy/modified version needs a license notice and license link or copy. External material may carry additional notices that should be preserved. See also [Wikipedia:Reusing Wikipedia content](https://en.wikipedia.org/wiki/Wikipedia:Reusing_Wikipedia_content).

Wikipedia media is licensed **per file**, and some locally hosted images are non-free/fair-use. Wikipedia's reuse policy warns that what is fair use for Wikipedia may not be fair use for another context. Therefore, neither a Wikipedia page image nor an API thumbnail should be cached or republished without checking the actual file description and the app's intended use.

## 2. MusicBrainz Cover Art Archive

### 2.1 Service identity and rate limits

The [Cover Art Archive overview](https://musicbrainz.org/doc/Cover_Art_Archive/) describes a cooperation between Internet Archive and MusicBrainz: images are stored on Internet Archive servers, curated by the MusicBrainz community, and indexed by **MusicBrainz Release ID (MBID)**. The [API documentation](https://musicbrainz.org/doc/Cover_Art_Archive/API) says:

> “Any requests to fetch cover art must go through the coverartarchive.org service.”

Its rate-limit section states:

> “There are currently no rate limiting rules in place at http://coverartarchive.org.”

However, individual endpoint sections also list **“503 if the user has exceeded their rate limit.”** The documentation therefore supplies **no numerical requests/second, requests/day, or concurrency quota**, while not guaranteeing that operational throttling is absent. Treat this as “no published numerical quota,” not as permission for unrestricted crawling. Honor any 429/503 and `Retry-After`, and use a conservative client-side limit.

Do not confuse CAA with the separate [MusicBrainz Web Service](https://musicbrainz.org/doc/MusicBrainz_API), whose root is `https://musicbrainz.org/ws/2/`. That metadata API says:

> “All users of the API must ensure that each of their client applications never make more than ONE call per second.”

Its [detailed throttling page](https://musicbrainz.org/doc/MusicBrainz_API/Rate_Limiting) also describes source-IP, User-Agent, and global throttling. Those rules and its commercial plans apply to the **metadata Web Service**, not to CAA image requests or CAA image copyright.

### 2.2 Looking up art by MusicBrainz release ID

The following patterns come from the [CAA API documentation](https://musicbrainz.org/doc/Cover_Art_Archive/API); they were **not executed** for this report:

| Lookup | Documented pattern and result |
|---|---|
| Release JSON listing | `https://coverartarchive.org/release/{release-mbid}/` — lists available art; the endpoint documentation describes a **307 redirect to `index.json`**. |
| Release front / back | `https://coverartarchive.org/release/{release-mbid}/front` and `/back` — redirects to the selected image. |
| Specific release image | `https://coverartarchive.org/release/{release-mbid}/{image-id}` — `{image-id}` values come from the JSON listing. |
| Release thumbnail | `https://coverartarchive.org/release/{release-mbid}/({image-id}\|front\|back)-(250\|500\|1200)` — supported thumbnail widths are **250, 500, and 1200 px**. |
| Release-group JSON | `https://coverartarchive.org/release-group/{release-group-mbid}/` — returns art for the group and the URL of the specific release from which it was sourced. |
| Release-group front | `https://coverartarchive.org/release-group/{release-group-mbid}/front`, `/front-250`, `/front-500`, or `/front-1200`. No release-group `/back` endpoint is documented. |

For an implementation, prefer the `images[].image` and `images[].thumbnails["250"]`, `["500"]`, or `["1200"]` URLs returned by the JSON listing over manually constructing filenames; this avoids assumptions about file extensions and image IDs. The top-level `release` field links back to MusicBrainz, and for release-group lookups it identifies the source release. Follow documented **307 redirects** while preserving the descriptive User-Agent and retry headers. A 404 can mean no release or no selected art and should not be retried indefinitely.

### 2.3 Metadata, licensing, and commercial use

The CAA JSON schema documents `image`, `thumbnails`, `types`, `front`, `back`, `comment`, `approved`, `edit`, and `id`, plus the top-level `release` link. It documents **no `license`, `license_url`, `copyright`, `attribution`, or `commercial_use` field**. In particular:

- `comment` is only “a free text comment”; no licensing meaning is assigned to it.
- `approved` means “whether the image was approved by the musicbrainz edit system.” It is not documented as legal or copyright approval.

The licensing premise therefore needs qualification: **rights may vary for a particular Internet Archive item or uploader declaration, but CAA does not provide a structured per-release or per-image license determination.** Do not infer a release-wide license, and do not treat `approved: true` as reuse permission.

The [CAA homepage](https://coverartarchive.org/) states:

> “All images are copyrighted by their respective copyright owners.”

The [overview](https://musicbrainz.org/doc/Cover_Art_Archive/) says **“Use the images at your own risk”** and asks users to be respectful of artists' and labels' rights. The [MusicBrainz data-license page](https://musicbrainz.org/doc/About/Data_License#Cover_art) separately states:

> “The MusicBrainz dataset does not contain cover art. Cover art is provided by the Cover Art Archive.”

Consequently, CC0 or CC BY-NC-SA terms for MusicBrainz database content must not be presented as a license for CAA images.

[Internet Archive's rights help](https://help.archive.org/help/rights) says uploaders often supply rights information in an item description or through a Creative Commons selection, but Internet Archive:

> “does not make guarantees as to the copyright status of items on archive.org and cannot guarantee information posted on item details or collection pages regarding copyright or other intellectual property rights.”

The current [Internet Archive Terms of Use](https://archive.org/about/terms) say:

> “Access to the Archive’s Collections is provided at no cost to you and is granted for scholarship and research purposes only.”

They also require use to be:

> “limited to noninfringing or fair use under copyright law.”

If a Creative Commons or other license has been declared for particular material, the terms allow use according to that license, “to the extent you trust the declaration and declarer (which is rarely the Internet Archive).” The [2014 terms-update notice](https://blog.archive.org/2014/12/30/update-to-terms-of-use/) shows that older blanket “noncommercial” wording and the offsite-copying-without-written-permission clause were removed; those older clauses should not be misquoted as current. The current scholarship/research, noninfringing/fair-use, and item-license language still provides **no blanket commercial-reuse grant for CAA images**.

**Practical result:** public accessibility and a personal/self-hosted deployment do not by themselves establish commercial permission, noncommercial permission, or fair use. Inspect the specific Internet Archive item and any declared license, then verify the rights holder's terms and required attribution. If no suitable license or other permission can be established, leave the image unused and mark it for manual review. No individual CAA release or image was inspected for this report, so no image-specific legal determination is made here.

### 2.4 Caching and respectful fetching

Internet Archive's [automated-access guide](https://archive.org/services/docs/api/bots.html) requires a descriptive bot User-Agent and recommends:

> “Cache responses - Avoid repeated requests for the same data”

It also says to honor **429** and `Retry-After` and to use exponential backoff. Its example of four concurrent downloads with a one-second delay is an example command, **not a CAA quota**.

No CAA-specific cache TTL, numerical caching quota, or persistent commercial-rehosting permission was found in the reviewed documentation. Technical caching is therefore separate from copyright permission: caching can reduce load, but it does not grant rehosting or commercial-reuse rights. For this app, use one in-flight CAA request as a conservative starting policy, fetch a 250/500/1200 px thumbnail rather than an original when sufficient, cache only after the rights review, and serve the local copy without repeated upstream requests.

## 3. Wikipedia REST API for artist summaries and images

### 3.1 Identify the exact API before comparing limits

“Wikipedia REST API” refers to several different host/path combinations. The [Wikimedia API catalog](https://www.mediawiki.org/wiki/Wikimedia_APIs#API_catalog), last edited 2026-12-18, distinguishes them as follows:

| API | Typical URL | Documented status and implementation guidance |
|---|---|---|
| MediaWiki Action API | `https://{project}/w/api.php?action={module}` | **Active.** |
| Current per-wiki MediaWiki Core REST API | `https://{project}/w/rest.php/v1/{endpoint}` | **Active.** Suitable for new integrations, subject to the global limits below. |
| RESTBase-associated Wikimedia REST API | `https://{project}/api/rest_v1/{endpoint}` | Overall **“Unclear”**; RESTBase technology is being deprecated, but the catalog says it is unclear whether the API itself is deprecated. Individual routes vary. |
| Central `api.wikimedia.org` Core API | `https://api.wikimedia.org/core/v1/{project}/{language}/{endpoint}` | The [migration document](https://wikitech.wikimedia.org/wiki/API_Portal/Deprecation#Core_API) says gradual deprecation was scheduled to start in **July 2026**, with replacement routes still to be determined. Avoid choosing it for a new integration. |

The catalog's exact legacy note is:

> “The technology backing this API, RESTBase, is being deprecated. Unclear if the API itself is deprecated.”

Therefore, do not use an unqualified “REST API rate limit” in client configuration or documentation. Record the host and path, and check the individual route's lifecycle.

### 3.2 REST versus Action API rate limits

The [global Wikimedia rate-limit table](https://mediawiki.org/wiki/Wikimedia_APIs/Rate_limits#Limits) applies to **Action API and REST APIs** and is enforced per user across sites and platforms. It publishes the same **10 / 200 / 2,000 requests/minute** identity tiers shown in §1.1 for Action and REST. **No official numerical current-Core-REST-specific quota, and no numerical current-Core-REST-versus-Action quota pair, was found.** General best practices recommend **3 or fewer concurrent requests**.

The [robot policy](https://wikitech.wikimedia.org/wiki/Robot_policy) does publish different numbers for its **RESTBase-associated `/api/` REST examples** and Action API:

| Channel | Unauthenticated | Authenticated | Scope |
|---|---|---|---|
| `/api/` REST examples | **3 concurrent**, below **5 req/s** | Up to **10 req/s**; concurrency not specified | Do not transfer these numbers automatically to `/w/rest.php/v1` Core REST. |
| `/w/api.php` Action API | **1 concurrent**, below **5 req/s** | **3 concurrent**, up to **10 req/s** | Also wait **5 s** after a request taking over **1 s**; batch where supported. |

For current Core REST, apply the global per-minute cap, the general concurrency guidance, the User-Agent policy, and `Retry-After`; no more specific numerical Core REST quota was located. A one-in-flight personal-app client remains a conservative choice.

The old central API Portal figures—**500 requests/hour/IP anonymous** and **5,000 requests/hour** for personal tokens, client-credentials apps, or authorization-code users—are explicitly labeled **“API Portal historical rate limits”** in the [deprecation document](https://wikitech.wikimedia.org/wiki/API_Portal/Deprecation#Rate_limits). It states:

> “As of March 2026, requests to api.wikimedia.org endpoints are subject to global Wikimedia API rate limits.”

Do not present those hourly figures as current quotas for Core REST, `/api/rest_v1`, or Action API. The global rate-limit page also notes that elevated limits embedded in some older owner-only tokens are still used for `api.wikimedia.org`; it gives no numerical value for those token-specific exceptions, so none should be inferred. No general requests/day quota is published.

### 3.3 Getting an artist summary and image

Yes, conditionally—if the page has a suitable image and the selected route is available.

**Current per-wiki Core REST** documents these options in its [reference](https://www.mediawiki.org/wiki/API:REST_API/Reference):

- `GET /w/rest.php/v1/search/page?q=...` searches titles/content. Each result can include an `excerpt`, short `description`, and a `thumbnail` containing a reduced-size version of the page's **lead image**, or `null` if none exists.
- `GET /w/rest.php/v1/page/{title}/links/media` returns media used on the page, up to **100 files**.
- `GET /w/rest.php/v1/file/{title}` returns file information and thumbnail, preferred-preview, and original download links. Its `file_description_url` points to the page containing license information and other metadata.
- `GET /w/rest.php/v1/page/{title}/bare` returns the page object and `html_url`, but its documented schema has **no thumbnail field**. Its `license` field describes the **wiki's content license**, not the license of an image used on the page.

**RESTBase-associated summary route:** the pattern

```text
https://en.wikipedia.org/api/rest_v1/page/summary/{title}
```

is documented by the old [Summary 1.3.0 specification](https://www.mediawiki.org/wiki/Specs/Summary/1.3.0) with `extract`, `extract_html`, `thumbnail.uri`, and `originalimage.uri`. The current [Wikimedia REST API quick start](https://www.mediawiki.org/wiki/Wikimedia_REST_API#Quick_start) still uses a summary example, but the specification was last edited in **2019** and the overall `/api/rest_v1` lifecycle is officially unclear. Verify the individual route before relying on it; do not assume the current Core REST bare-page endpoint returns the same fields.

**Action API alternative:** [PageImages](https://www.mediawiki.org/wiki/Extension:PageImages#API) supports:

```text
action=query&prop=pageimages&titles={title}
&piprop=thumbnail|name|original
&pithumbsize=500
```

It returns a thumbnail, image title, and/or original image **if a suitable page image exists**. `pilimit` can return properties for up to **50 pages**. `pilicense` defaults to `free`; `any` means “Best image, whether free or non-free” and is **not** a reuse permission. Even the `free` filter is a metadata filter, not a legal warranty. PageImages also warns that if no suitable image is found or all images score badly, the page will have no image.

For a new integration, prefer the active Core REST search/media routes or Action API PageImages, then resolve the exact file title and inspect its file description and Commons `imageinfo` metadata as described in §1.4–§1.6. A lead image is not guaranteed to be an artist photo—it can be a logo, album cover, or non-free local image. Always verify the actual file and intended use before caching it.

### 3.4 Summary and image licensing

The licensing rules in §1.5–§1.7 apply unchanged. The [Wikimedia content-reuse guide](https://www.mediawiki.org/wiki/Wikimedia_APIs/Content_reuse) instructs reusers to **check the license, provide attribution, and indicate changes**; Commons content is licensed individually. Wikipedia summary text has its own attribution/ShareAlike obligations, while each image has a separate file license. A page-level `license` field or a `pilicense=free`/`any` response must never be substituted for that file-level review.

## 4. General best practices for respectful API usage

### 4.1 Caching strategy

1. **Use a persistent local cache keyed by provider, canonical entity/asset ID, and variant.** For example, distinguish release MBID from release-group MBID and a 500 px thumbnail from an original. Do not key only by artist name.
2. **Single-flight duplicate work.** If ten UI views request the same missing image, issue one upstream request and share its result. Persist failures as retryable state rather than retrying on every render.
3. **Honor HTTP caching semantics.** RFC 9111 §3 says a cache must not store a response containing `no-store`; §§4.2–4.3 define freshness and validation. Honor `Cache-Control`, `Expires`, `ETag`, and `Last-Modified`; use conditional requests (`If-None-Match` / `If-Modified-Since`) and retain the cached body on 304 where appropriate. See [RFC 9111](https://www.rfc-editor.org/rfc/rfc9111) and [RFC 9110 §13](https://www.rfc-editor.org/rfc/rfc9110#section-13).
4. **Make refresh explicit and infrequent.** For a personal offline-first library, fetch on user action and revalidate on a later explicit refresh rather than polling. A long-lived local image cache is preferable to hotlinking, but it does not eliminate license obligations.
5. **Cache license metadata with the bytes.** Separating an image from its required creator/license/source record can make reuse non-compliant. Keep the original unmodified file where feasible and record any derivatives separately.
6. **Use bounded negative caching.** Cache “not found” briefly with exponential backoff so a missing artist does not cause a request on every page view. Do not permanently cache a transient 429/5xx as “no image.”
7. **Protect private data.** Do not put authenticated responses into a shared cache contrary to RFC 9111 §3.5, and provide a way to purge cached assets and provenance.

### 4.2 User-Agent and request headers

- Send a stable app name/version plus a maintained project URL and operator contact on every request, including image-byte downloads and redirects.
- For the separate MusicBrainz Web Service, use its suggested `Application name/<version> (contact-url)` or `(contact-email)` form. Internet Archive's automated-access guide requires the tool/bot name and version; AI agents are additionally asked to identify the model.
- Do not impersonate a browser or rotate identities to avoid blocks.
- Send `Accept-Encoding: gzip` for textual API responses where supported, not for already-compressed media.
- Preserve and honor rate-limit and retry response headers. Never strip `Retry-After` at a redirect or retry layer.

### 4.3 Rate-limiting approach

- Implement a **per-provider token bucket/leaky bucket plus a concurrency semaphore**, configured at or below every applicable documented limit. For Wikimedia, account for the fact that the API quota is global across projects rather than separate per wiki.
- Where no numerical quota is published, as for CAA, record that evidence gap rather than inventing a rate. Use a conservative client-side delay/concurrency policy, honor 429/503 and `Retry-After`, and recheck the documentation before increasing load.
- Start conservatively with one in-flight request per provider for a personal app; increase only within the provider's documented concurrency and rate rules. Apply the separate Wikimedia media cap of 2 and 25 Mbps when downloading files.
- On 429 or 503, wait the full `Retry-After` duration. [RFC 9110 §10.2.3](https://www.rfc-editor.org/rfc/rfc9110#section-10.2.3) says the field indicates “how long the user agent ought to wait before making a follow-up request.” Otherwise use capped exponential backoff with jitter; Wikimedia specifies at least **5 seconds** when its 429/503 response lacks the header.
- For non-interactive Wikimedia Action API jobs, send the recommended `maxlag=5` and pause when the server reports excessive lag. Batch metadata lookups where supported.
- Stop after repeated throttling and surface a user-visible “try again later” state. Do not evade limits with multiple accounts, IP addresses, or User-Agents.

### 4.4 Recommended baseline for this repository

1. Keep all network fetching behind an explicit user action, as required by [ADR-0004](../adr/0004-no-outbound-calls-without-user-request.md); the library must remain usable offline.
2. Resolve and confirm the exact artist/release identity before downloading. Do not auto-select ambiguous name-search results.
3. Fetch a standard thumbnail rather than an original unless the user actually needs a larger image; download once and serve the local file.
4. Before storing or displaying an asset, record its source page, creator, exact license, attribution, and intended-use restrictions. If the license cannot be determined, leave the image unused and show a manual-review state.
5. Display attribution in the UI or a directly linked credits view, and provide a purge/refresh mechanism for corrected licenses or takedown requests.
6. Recheck current provider documentation before enabling bulk fetching; the Wikimedia limits are explicitly experimental and other providers may change terms independently of their content licenses.

## Primary sources

- [Wikimedia Foundation Terms of Use](https://foundation.wikimedia.org/wiki/Policy:Terms_of_Use), especially §§7 and 12.
- [Wikimedia Foundation API Usage Guidelines](https://foundation.wikimedia.org/wiki/Policy:Wikimedia_Foundation_API_Usage_Guidelines).
- [Wikimedia Foundation User-Agent Policy](https://foundation.wikimedia.org/wiki/Policy:Wikimedia_Foundation_User-Agent_Policy).
- [Wikimedia API rate limits](https://mediawiki.org/wiki/Wikimedia_APIs/Rate_limits) and [FAQ](https://mediawiki.org/wiki/Wikimedia_APIs/Rate_limits/FAQ).
- [MediaWiki Action API etiquette](https://mediawiki.org/wiki/API:Etiquette), [search](https://www.mediawiki.org/wiki/API:Search), [Imageinfo](https://www.mediawiki.org/wiki/API:Imageinfo), and [maxlag](https://www.mediawiki.org/wiki/Manual:Maxlag_parameter).
- [Wikimedia robot policy](https://wikitech.wikimedia.org/wiki/Robot_policy) and [external request-limit overview](https://wikitech.wikimedia.org/wiki/External_request_limits).
- [Commons licensing](https://commons.wikimedia.org/wiki/Commons:Licensing), [reuse guide](https://commons.wikimedia.org/wiki/Commons:Reusing_content_outside_Wikimedia), [license summaries](https://commons.wikimedia.org/wiki/Commons:Reusing_content_outside_Wikimedia/licenses), [technical reuse](https://commons.wikimedia.org/wiki/Commons:Reusing_content_outside_Wikimedia/technical), and [machine-readable metadata](https://commons.wikimedia.org/wiki/Commons:Machine-readable_data).
- [Wikipedia reuse policy](https://en.wikipedia.org/wiki/Wikipedia:Reusing_Wikipedia_content).
- [Wikimedia API catalog](https://www.mediawiki.org/wiki/Wikimedia_APIs#API_catalog), [Core REST reference](https://www.mediawiki.org/wiki/API:REST_API/Reference), [Wikimedia REST API](https://www.mediawiki.org/wiki/Wikimedia_REST_API), [RESTBase deprecation](https://www.mediawiki.org/wiki/RESTBase/deprecation), [API Portal deprecation and historical limits](https://wikitech.wikimedia.org/wiki/API_Portal/Deprecation), [PageImages](https://www.mediawiki.org/wiki/Extension:PageImages#API), [Summary 1.3.0](https://www.mediawiki.org/wiki/Specs/Summary/1.3.0), and [content-reuse guide](https://www.mediawiki.org/wiki/Wikimedia_APIs/Content_reuse).
- [Cover Art Archive](https://musicbrainz.org/doc/Cover_Art_Archive/), [CAA API](https://musicbrainz.org/doc/Cover_Art_Archive/API), [CAA homepage](https://coverartarchive.org/), [MusicBrainz data license](https://musicbrainz.org/doc/About/Data_License), [MusicBrainz Web Service](https://musicbrainz.org/doc/MusicBrainz_API), and [its rate limiting](https://musicbrainz.org/doc/MusicBrainz_API/Rate_Limiting).
- [Internet Archive Terms of Use](https://archive.org/about/terms), [2014 terms update](https://blog.archive.org/2014/12/30/update-to-terms-of-use/), [rights help](https://help.archive.org/help/rights), and [automated-access guide](https://archive.org/services/docs/api/bots.html).
- [Creative Commons attribution practices](https://wiki.creativecommons.org/wiki/Recommended_practices_for_attribution), [CC BY-SA 4.0 legal code](https://creativecommons.org/licenses/by-sa/4.0/legalcode.en), [CC0 1.0 legal code](https://creativecommons.org/publicdomain/zero/1.0/legalcode.en), and [Public Domain Mark 1.0](https://creativecommons.org/publicdomain/mark/1.0/).
- [RFC 9110: HTTP Semantics](https://www.rfc-editor.org/rfc/rfc9110) and [RFC 9111: HTTP Caching](https://www.rfc-editor.org/rfc/rfc9111).
