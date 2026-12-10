package client

import (
	"errors"
	"fmt"
	"net/http"
	"strings"
)

// Problem is an RFC 9457 problem document with meshuptime's extensions.
type Problem struct {
	Type       string       `json:"type"`
	Title      string       `json:"title"`
	Status     int          `json:"status"`
	Code       string       `json:"code"`
	Detail     *string      `json:"detail,omitempty"`
	Errors     []FieldError `json:"errors,omitempty"`
	RequestID  *string      `json:"request_id,omitempty"`
	ResourceID *string      `json:"resource_id,omitempty"`
}

// FieldError is one failed validation rule; Path is dotted, e.g. `check.url`.
type FieldError struct {
	Path    string `json:"path"`
	Message string `json:"message"`
}

// Error is a non-2xx response.
type Error struct {
	Method     string
	Path       string
	StatusCode int
	// Problem is set when the body was a problem document.
	Problem *Problem
	// Body is the start of a body that was not a problem document.
	Body string
}

func (e *Error) Error() string {
	var b strings.Builder
	fmt.Fprintf(&b, "%s %s: %d %s", e.Method, e.Path, e.StatusCode, http.StatusText(e.StatusCode))
	if p := e.Problem; p != nil {
		if p.Title != "" {
			fmt.Fprintf(&b, ": %s", p.Title)
		}
		if p.Detail != nil && *p.Detail != "" {
			fmt.Fprintf(&b, ": %s", *p.Detail)
		}
		for _, fe := range p.Errors {
			fmt.Fprintf(&b, "; %s: %s", fe.Path, fe.Message)
		}
		if p.Code != "" {
			fmt.Fprintf(&b, " (code %s", p.Code)
			if p.RequestID != nil {
				fmt.Fprintf(&b, ", request id %s", *p.RequestID)
			}
			b.WriteString(")")
		}
	} else if e.Body != "" {
		fmt.Fprintf(&b, ": %s", e.Body)
	}
	return b.String()
}

// StatusOf is the HTTP status of an *Error in err's chain, or 0.
func StatusOf(err error) int {
	var e *Error
	if errors.As(err, &e) {
		return e.StatusCode
	}
	return 0
}

// ProblemOf is the problem document of an *Error in err's chain, or nil.
func ProblemOf(err error) *Problem {
	var e *Error
	if errors.As(err, &e) {
		return e.Problem
	}
	return nil
}
