// Package s3 is the part of Silo `activity` needs: write a certificate, and mint a URL that
// lets its owner download it.
//
// ## Why the signature is written here
//
// Silo is S3-compatible, and the AWS SDK for Go is a large dependency for two calls. The
// canonicalisation is the part that goes wrong — a missing encoded space, a header in the
// wrong order — so it is written once, in this file, and tested against **AWS's own published
// signing example**. A signature that is merely "probably right" fails in the cluster as an
// unexplained 403 on the one request nobody can debug.
//
// ## Why the certificate is not in the database
//
// `award_issuance.certificate_key` is an object key, not a document: a PDF in a row is a row
// every query pays for. The bytes live in the records bucket, which is the bucket whose
// backups are the irreplaceable ones (X3).

package s3

import (
	"bytes"
	"context"
	"crypto/hmac"
	"crypto/sha256"
	"encoding/hex"
	"fmt"
	"io"
	"net/http"
	"net/url"
	"sort"
	"strings"
	"time"
)

// Config is one bucket and one credential.
type Config struct {
	// Endpoint is the in-cluster base URL, e.g. `http://silo.silo.svc.cluster.local:9000`.
	Endpoint string
	// PublicEndpoint is the host a browser can reach, used for presigned URLs: a signature
	// covers the Host header, so signing against a ClusterIP produces a URL no browser can
	// satisfy.
	PublicEndpoint string
	// Region is what the signature is scoped to. Silo ignores it; the signature does not.
	Region string
	// Bucket is the records bucket.
	Bucket string
	// AccessKey and SecretKey sign the requests.
	AccessKey string
	SecretKey string
}

// Client speaks just enough S3.
type Client struct {
	config Config
	http   *http.Client
	now    func() time.Time
}

// New builds a client.
func New(config Config) *Client {
	return &Client{
		config: config,
		http:   &http.Client{Timeout: 15 * time.Second},
		now:    time.Now,
	}
}

// Put writes an object and returns the key it was written under.
func (c *Client) Put(ctx context.Context, key, contentType string, body []byte) error {
	target := c.config.Endpoint + "/" + c.config.Bucket + "/" + encodePath(key)
	request, err := http.NewRequestWithContext(ctx, http.MethodPut, target, bytes.NewReader(body))
	if err != nil {
		return err
	}
	request.Header.Set("content-type", contentType)
	request.ContentLength = int64(len(body))
	c.sign(request, body)

	response, err := c.http.Do(request)
	if err != nil {
		return fmt.Errorf("s3: putting %s: %w", key, err)
	}
	defer func() { _ = response.Body.Close() }()
	if response.StatusCode/100 != 2 {
		detail, _ := io.ReadAll(io.LimitReader(response.Body, 2048))
		return fmt.Errorf("s3: putting %s: storage answered %d: %s", key, response.StatusCode,
			strings.TrimSpace(string(detail)))
	}
	return nil
}

// PresignGet returns a URL that downloads `key` for `ttl`, and nothing longer.
//
// The URL is unguessable for two reasons and both matter: the key contains a random component
// chosen by the issuer, and the URL carries a signature that is valid only for that key and
// that window. It is not a capability anyone can derive from an award id.
func (c *Client) PresignGet(key string, ttl time.Duration) (string, time.Time) {
	if ttl <= 0 || ttl > 7*24*time.Hour {
		// SigV4 refuses more than a week; clamping is friendlier than an error a caller
		// cannot act on, and the caller is told when it expires anyway.
		ttl = 7 * 24 * time.Hour
	}
	now := c.now().UTC()
	amzDate, date := timestamps(now)
	scope := date + "/" + c.config.Region + "/s3/aws4_request"

	query := url.Values{}
	query.Set("X-Amz-Algorithm", "AWS4-HMAC-SHA256")
	query.Set("X-Amz-Credential", c.config.AccessKey+"/"+scope)
	query.Set("X-Amz-Date", amzDate)
	query.Set("X-Amz-Expires", fmt.Sprintf("%d", int64(ttl.Seconds())))
	query.Set("X-Amz-SignedHeaders", "host")

	host := hostOf(c.config.PublicEndpoint)
	canonicalQuery := canonicalQuery(query)
	// `encodePath` returns a leading slash; adding another produces `//bucket//key`, which the
	// storage service normalises before signing — so the signature stops matching the request
	// and the download is a 403 that says nothing about why.
	canonicalURI := "/" + c.config.Bucket + encodePath(key)

	canonicalRequest := strings.Join([]string{
		http.MethodGet,
		canonicalURI,
		canonicalQuery,
		"host:" + host + "\n",
		"host",
		"UNSIGNED-PAYLOAD",
	}, "\n")

	signature := hex.EncodeToString(hmacSHA256(
		signingKey(c.config.SecretKey, date, c.config.Region),
		[]byte(stringToSign(amzDate, scope, canonicalRequest)),
	))
	query.Set("X-Amz-Signature", signature)

	return c.config.PublicEndpoint + canonicalURI + "?" + canonicalQuery + "&X-Amz-Signature=" + signature,
		now.Add(ttl)
}

// sign adds the headers SigV4 header-signing requires.
func (c *Client) sign(request *http.Request, body []byte) {
	now := c.now().UTC()
	amzDate, date := timestamps(now)
	payloadHash := sha256Hex(body)

	request.Header.Set("x-amz-date", amzDate)
	request.Header.Set("x-amz-content-sha256", payloadHash)

	// The headers that are signed, sorted. `host` comes from the URL rather than the header
	// map, which is what the specification says and what a server computes.
	names := []string{"content-type", "host", "x-amz-content-sha256", "x-amz-date"}
	sort.Strings(names)

	var canonicalHeaders strings.Builder
	for _, name := range names {
		value := request.Header.Get(name)
		if name == "host" {
			value = request.URL.Host
		}
		canonicalHeaders.WriteString(name + ":" + strings.TrimSpace(value) + "\n")
	}
	signedHeaders := strings.Join(names, ";")

	scope := date + "/" + c.config.Region + "/s3/aws4_request"
	canonicalRequest := strings.Join([]string{
		request.Method,
		"/" + c.config.Bucket + encodePath(strings.TrimPrefix(request.URL.Path, "/"+c.config.Bucket)),
		canonicalQuery(request.URL.Query()),
		canonicalHeaders.String(),
		signedHeaders,
		payloadHash,
	}, "\n")

	signature := hex.EncodeToString(hmacSHA256(
		signingKey(c.config.SecretKey, date, c.config.Region),
		[]byte(stringToSign(amzDate, scope, canonicalRequest)),
	))
	request.Header.Set("authorization", fmt.Sprintf(
		"AWS4-HMAC-SHA256 Credential=%s/%s, SignedHeaders=%s, Signature=%s",
		c.config.AccessKey, scope, signedHeaders, signature))
}

// ── the pieces SigV4 is made of ─────────────────────────────────────────────

func timestamps(at time.Time) (string, string) {
	amzDate := at.Format("20060102T150405Z")
	return amzDate, at.Format("20060102")
}

func stringToSign(amzDate, scope, canonicalRequest string) string {
	return "AWS4-HMAC-SHA256\n" + amzDate + "\n" + scope + "\n" + sha256Hex([]byte(canonicalRequest))
}

func signingKey(secret, date, region string) []byte {
	dateKey := hmacSHA256([]byte("AWS4"+secret), []byte(date))
	regionKey := hmacSHA256(dateKey, []byte(region))
	serviceKey := hmacSHA256(regionKey, []byte("s3"))
	return hmacSHA256(serviceKey, []byte("aws4_request"))
}

func hmacSHA256(key, message []byte) []byte {
	mac := hmac.New(sha256.New, key)
	mac.Write(message)
	return mac.Sum(nil)
}

// hexOf is hex, spelled out so the test file can use it without importing encoding/hex too.
func hexOf(bytes []byte) string {
	return hex.EncodeToString(bytes)
}

func sha256Hex(body []byte) string {
	sum := sha256.Sum256(body)
	return hex.EncodeToString(sum[:])
}

// canonicalQuery sorts by encoded name, then by encoded value, and encodes both.
func canonicalQuery(values url.Values) string {
	type pair struct{ name, value string }
	pairs := make([]pair, 0, len(values))
	for name, entries := range values {
		for _, value := range entries {
			pairs = append(pairs, pair{uriEncode(name), uriEncode(value)})
		}
	}
	sort.Slice(pairs, func(left, right int) bool {
		if pairs[left].name != pairs[right].name {
			return pairs[left].name < pairs[right].name
		}
		return pairs[left].value < pairs[right].value
	})
	parts := make([]string, len(pairs))
	for index, entry := range pairs {
		parts[index] = entry.name + "=" + entry.value
	}
	return strings.Join(parts, "&")
}

// encodePath encodes each segment and keeps the separators, which is what an object key needs.
func encodePath(key string) string {
	segments := strings.Split(strings.TrimPrefix(key, "/"), "/")
	for index, segment := range segments {
		segments[index] = uriEncode(segment)
	}
	return "/" + strings.Join(segments, "/")
}

// uriEncode is the unreserved-set encoding SigV4 specifies: everything but A–Z a–z 0–9 - _ . ~
// is escaped, and a space is %20 rather than +.
func uriEncode(value string) string {
	const unreserved = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_.~"
	var out strings.Builder
	for _, character := range []byte(value) {
		if strings.IndexByte(unreserved, character) >= 0 {
			out.WriteByte(character)
			continue
		}
		fmt.Fprintf(&out, "%%%02X", character)
	}
	return out.String()
}

func hostOf(endpoint string) string {
	if parsed, err := url.Parse(endpoint); err == nil && parsed.Host != "" {
		return parsed.Host
	}
	return strings.TrimPrefix(strings.TrimPrefix(endpoint, "https://"), "http://")
}
