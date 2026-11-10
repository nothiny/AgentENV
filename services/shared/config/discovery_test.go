package config

import (
	"encoding/json"
	"testing"
	"time"
)

func TestKubernetesDiscoveryMaxStaleness(t *testing.T) {
	for _, tc := range []struct {
		input string
		want  time.Duration
		valid bool
	}{
		{`{"namespace":"default"}`, 3 * time.Minute, true},
		{`{"namespace":"default","max_staleness":"45s"}`, 45 * time.Second, true},
		{`{"max_staleness":"0s"}`, 0, false},
		{`{"max_staleness":"-1s"}`, 0, false},
		{`{"max_staleness":30}`, 0, false},
		{`{"max_staleness":"invalid"}`, 0, false},
	} {
		t.Run(tc.input, func(t *testing.T) {
			var cfg SchedulerDiscoveryKubernetesConfig
			err := json.Unmarshal([]byte(tc.input), &cfg)
			if (err == nil) != tc.valid {
				t.Fatalf("Unmarshal error=%v valid=%v", err, tc.valid)
			}
			if !tc.valid {
				return
			}
			if cfg.Namespace != "default" || cfg.EffectiveMaxStaleness() != tc.want {
				t.Fatalf("decoded config: %+v", cfg)
			}
			encoded, err := json.Marshal(cfg)
			if err != nil {
				t.Fatal(err)
			}
			var roundtrip SchedulerDiscoveryKubernetesConfig
			if err := json.Unmarshal(encoded, &roundtrip); err != nil || roundtrip.EffectiveMaxStaleness() != tc.want {
				t.Fatalf("duration roundtrip %s: %+v, %v", encoded, roundtrip, err)
			}
		})
	}
}
