// Package upstream is the two calls this service makes to other services.
//
// Both are narrow on purpose:
//
//   - **`geodata`** answers "what is this entity, and is it published?" once, at activation
//     start. That is where `entity_name` and `entity_elevation_m` come from, and capturing
//     them is the whole point — a client cannot be trusted to say what it is activating.
//   - **`core`** answers "does this account hold this callsign, verified?". A participant
//     holds no roles, so this is a fact about the account rather than an authorisation
//     decision; it is `POST /internal/callsigns/verify`, with a service token.
//
// Neither is used to compose a response. A screen that needs two domains makes two calls.
package upstream

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/http"
	"strings"
	"sync"
	"time"

	"github.com/google/uuid"

	"github.com/myota-platform/myota-new/apps/activity/internal/activations"
)

// ErrNotPublished means the entity is not in the published catalogue.
var ErrNotPublished = errors.New("upstream: the entity is not published")

// ErrCallsignNotVerified means the account does not hold that callsign, verified.
var ErrCallsignNotVerified = errors.New("upstream: the callsign is not verified for this account")

// ErrNotAuthorized means `core` refused the scope, or could not be asked.
var ErrNotAuthorized = errors.New("upstream: the account may not do that")

// httpClient bounds every call. Five seconds, the same budget `geodata` allows for its own
// cross-service reads: long enough for a cold replica, short enough that a caller waiting on
// a logging screen notices the right thing.
func httpClient() *http.Client {
	return &http.Client{Timeout: 5 * time.Second}
}

// Geodata reads the published catalogue.
type Geodata struct {
	base string
	http *http.Client
}

// NewGeodata builds the catalogue client.
func NewGeodata(base string) *Geodata {
	return &Geodata{base: strings.TrimRight(base, "/"), http: httpClient()}
}

// entityBody is the part of `GET /v1/entities/{id}` this service reads.
type entityBody struct {
	ID              uuid.UUID `json:"id"`
	ProgrammeID     uuid.UUID `json:"programmeId"`
	Name            string    `json:"name"`
	Status          string    `json:"status"`
	ElevationMetres *float64  `json:"elevationMetres"`
}

// Published returns the entity, or `ErrNotPublished` when it is not in the public catalogue.
//
// The endpoint already answers `404` for a draft or retired entity, so a `404` here is the
// same fact: there is nothing published by that id.
func (g *Geodata) Published(ctx context.Context, entityID uuid.UUID) (activations.Place, error) {
	request, err := http.NewRequestWithContext(ctx, http.MethodGet,
		fmt.Sprintf("%s/v1/entities/%s", g.base, entityID), nil)
	if err != nil {
		return activations.Place{}, err
	}
	request.Header.Set("accept", "application/json")

	response, err := g.http.Do(request)
	if err != nil {
		return activations.Place{}, fmt.Errorf("%w: %v", ErrNotPublished, err)
	}
	defer func() { _ = response.Body.Close() }()

	if response.StatusCode == http.StatusNotFound {
		return activations.Place{}, ErrNotPublished
	}
	if response.StatusCode != http.StatusOK {
		return activations.Place{}, fmt.Errorf("%w: the catalogue answered %d",
			ErrNotPublished, response.StatusCode)
	}

	var body entityBody
	if err := json.NewDecoder(io.LimitReader(response.Body, 1<<20)).Decode(&body); err != nil {
		return activations.Place{}, fmt.Errorf("%w: %v", ErrNotPublished, err)
	}
	if body.Status != "published" {
		// Belt and braces: the endpoint filters on published, and a status that is not
		// published here means the catalogue answered something this service must not
		// attribute an activation to.
		return activations.Place{}, ErrNotPublished
	}
	return activations.Place{
		ID:              body.ID,
		ProgrammeID:     body.ProgrammeID,
		Name:            body.Name,
		ElevationMetres: body.ElevationMetres,
	}, nil
}

// Core asks `core` the two questions this service cannot answer alone: whether an account
// holds a verified callsign, and whether it may manage awards for a programme.
type Core struct {
	base   string
	name   string
	secret string
	http   *http.Client

	// token is the service token, cached until shortly before it expires. A token per
	// request would double every logging write's latency for a credential that is valid for
	// sixty seconds anyway.
	mutex     sync.Mutex
	token     string
	expiresAt time.Time
}

// NewCore builds the client.
func NewCore(base, name, secret string) *Core {
	return &Core{base: strings.TrimRight(base, "/"), name: name, secret: secret, http: httpClient()}
}

// Verified returns nil when the account holds the callsign and it is verified, and
// `ErrCallsignNotVerified` otherwise.
func (c *Core) Verified(ctx context.Context, accountID uuid.UUID, callsign string) error {
	token, err := c.serviceToken(ctx)
	if err != nil {
		return err
	}

	body, err := json.Marshal(map[string]any{"accountId": accountID, "callsign": callsign})
	if err != nil {
		return err
	}
	request, err := http.NewRequestWithContext(ctx, http.MethodPost,
		c.base+"/internal/callsigns/verify", bytes.NewReader(body))
	if err != nil {
		return err
	}
	request.Header.Set("content-type", "application/json")
	request.Header.Set("authorization", "Bearer "+token)

	response, err := c.http.Do(request)
	if err != nil {
		return fmt.Errorf("%w: %v", ErrCallsignNotVerified, err)
	}
	defer func() { _ = response.Body.Close() }()

	// Anything that is not a clear "yes" is a no. A core that is unreachable must not let an
	// activation start under an unverified callsign; the caller is told to try again.
	if response.StatusCode != http.StatusOK {
		return fmt.Errorf("%w: core answered %d", ErrCallsignNotVerified, response.StatusCode)
	}
	var answer struct {
		Verified bool `json:"verified"`
	}
	if err := json.NewDecoder(io.LimitReader(response.Body, 1<<16)).Decode(&answer); err != nil {
		return fmt.Errorf("%w: %v", ErrCallsignNotVerified, err)
	}
	if !answer.Verified {
		return ErrCallsignNotVerified
	}
	return nil
}

// Allows asks `core` whether `accountID` may perform `scope` for `programmeID`.
//
// The decision is computed from the open grants on every call (ADR-0013), so a revoked role is
// effective on the next request rather than at token expiry. An unreachable `core` is a `no`:
// an authorisation question that cannot be answered is not a licence to proceed.
func (c *Core) Allows(ctx context.Context, accountID, sessionID uuid.UUID, scope string, programmeID uuid.UUID) error {
	token, err := c.serviceToken(ctx)
	if err != nil {
		return err
	}

	body, err := json.Marshal(map[string]any{
		"accountId":   accountID,
		"sessionId":   sessionID,
		"scope":       scope,
		"programmeId": programmeID,
	})
	if err != nil {
		return err
	}
	request, err := http.NewRequestWithContext(ctx, http.MethodPost,
		c.base+"/internal/authorize", bytes.NewReader(body))
	if err != nil {
		return err
	}
	request.Header.Set("content-type", "application/json")
	request.Header.Set("authorization", "Bearer "+token)

	response, err := c.http.Do(request)
	if err != nil {
		return fmt.Errorf("%w: %v", ErrNotAuthorized, err)
	}
	defer func() { _ = response.Body.Close() }()
	if response.StatusCode != http.StatusOK {
		return fmt.Errorf("%w: core answered %d", ErrNotAuthorized, response.StatusCode)
	}

	var answer struct {
		Allowed bool   `json:"allowed"`
		Reason  string `json:"reason"`
	}
	if err := json.NewDecoder(io.LimitReader(response.Body, 1<<16)).Decode(&answer); err != nil {
		return fmt.Errorf("%w: %v", ErrNotAuthorized, err)
	}
	if !answer.Allowed {
		return fmt.Errorf("%w: %s", ErrNotAuthorized, answer.Reason)
	}
	return nil
}

// serviceToken returns a cached service token, fetching one when it is missing or nearly due.
func (c *Core) serviceToken(ctx context.Context) (string, error) {
	c.mutex.Lock()
	defer c.mutex.Unlock()

	if c.token != "" && time.Now().Before(c.expiresAt) {
		return c.token, nil
	}

	body, err := json.Marshal(map[string]string{"service": c.name, "secret": c.secret})
	if err != nil {
		return "", err
	}
	request, err := http.NewRequestWithContext(ctx, http.MethodPost,
		c.base+"/internal/token", bytes.NewReader(body))
	if err != nil {
		return "", err
	}
	request.Header.Set("content-type", "application/json")

	response, err := c.http.Do(request)
	if err != nil {
		return "", fmt.Errorf("%w: %v", ErrCallsignNotVerified, err)
	}
	defer func() { _ = response.Body.Close() }()
	if response.StatusCode != http.StatusOK {
		return "", fmt.Errorf("%w: the service token exchange answered %d",
			ErrCallsignNotVerified, response.StatusCode)
	}

	var issued struct {
		AccessToken string    `json:"accessToken"`
		ExpiresAt   time.Time `json:"expiresAt"`
	}
	if err := json.NewDecoder(io.LimitReader(response.Body, 1<<16)).Decode(&issued); err != nil {
		return "", fmt.Errorf("%w: %v", ErrCallsignNotVerified, err)
	}
	c.token = issued.AccessToken
	// Renew fifteen seconds early: a token that expires in flight turns one failed write
	// into a confusing 401 rather than a retry.
	c.expiresAt = issued.ExpiresAt.Add(-15 * time.Second)
	return c.token, nil
}
