import type { PickingInfo } from '@deck.gl/core';
import { LineLayer, ScatterplotLayer } from '@deck.gl/layers';
import { MapboxOverlay } from '@deck.gl/mapbox';
import maplibregl, { type StyleSpecification } from 'maplibre-gl';

import type {
  EdgeSnapshot,
  EdgeType,
  GraphDeltaEvent,
  GraphSnapshot,
  NodeSnapshot,
  NodeState,
  VisualizationPlugin,
  VisualizationPluginCallbacks,
} from '../../../src/plugins/contract';

interface GeoNodeDatum {
  node_id: string;
  state: NodeState;
  position: [number, number]; // [longitude, latitude]
  isHighlighted: boolean;
  isRootCause: boolean;
  inCycle: boolean;
}

interface GeoEdgeDatum {
  from: string;
  to: string;
  sourcePosition: [number, number];
  targetPosition: [number, number];
  edgeType: EdgeType;
}

type RgbaColor = [number, number, number, number];

const DEFAULT_CENTER: [number, number] = [-99.1332, 19.4326]; // CDMX default center
const DEFAULT_ZOOM = 11;

/**
 * Free, zero-API-key dark raster basemap style (Carto Dark Matter) for MapLibre GL JS.
 */
const DARK_RASTER_STYLE: StyleSpecification = {
  version: 8,
  sources: {
    'carto-dark': {
      type: 'raster',
      tiles: [
        'https://a.basemaps.cartocdn.com/dark_all/{z}/{x}/{y}@2x.png',
        'https://b.basemaps.cartocdn.com/dark_all/{z}/{x}/{y}@2x.png',
        'https://c.basemaps.cartocdn.com/dark_all/{z}/{x}/{y}@2x.png',
      ],
      tileSize: 256,
      attribution: '&copy; OpenStreetMap contributors &copy; CARTO',
    },
  },
  layers: [
    {
      id: 'carto-dark-layer',
      type: 'raster',
      source: 'carto-dark',
      minzoom: 0,
      maxzoom: 20,
    },
  ],
};

function nodeStateColor(state: NodeState): RgbaColor {
  switch (state) {
    case 'OK':
      return [16, 185, 129, 235]; // Emerald
    case 'DEGRADED':
      return [245, 158, 11, 240]; // Amber
    case 'DOWN':
      return [239, 68, 68, 255]; // Crimson
  }
}

function edgeTypeColor(edgeType: EdgeType): RgbaColor {
  switch (edgeType.type) {
    case 'hard_depends':
      return [248, 113, 113, 185];
    case 'routes_through':
      return [56, 189, 248, 190];
    case 'redundant_group':
      return [251, 191, 36, 185];
    case 'soft_depends':
      return [148, 163, 184, 140];
  }
}

/**
 * Decoupled 2D Geospatial Topology Visualization Plugin built with MapLibre GL JS + Deck.gl.
 * Manages all WebGL state imperatively with ZERO React coupling and guarantees explicit GPU
 * cleanup (`overlay.finalize()` + `map.remove()`) inside `unmount()`.
 */
export class GeoMap2dPlugin implements VisualizationPlugin {
  public readonly id = 'geo-map-2d';
  public readonly name = 'Geo Map 2D (Deck.gl + MapLibre)';

  private container: HTMLElement | null = null;
  private map: maplibregl.Map | null = null;
  private overlay: MapboxOverlay | null = null;
  private callbacks: VisualizationPluginCallbacks | null = null;

  private readonly nodes = new Map<string, NodeSnapshot>();
  private edges: EdgeSnapshot[] = [];
  private readonly highlightedIds = new Set<string>();
  private readonly rootCauseIds = new Set<string>();
  private mounted = false;

  public mount(
    container: HTMLElement,
    initialSnapshot: GraphSnapshot,
    callbacks: VisualizationPluginCallbacks,
  ): void {
    if (this.mounted) {
      this.unmount();
    }

    this.container = container;
    this.callbacks = callbacks;
    this.applySnapshot(initialSnapshot);

    const mapDiv = document.createElement('div');
    mapDiv.style.width = '100%';
    mapDiv.style.height = '100%';
    container.replaceChildren(mapDiv);

    const initialCenter = this.computeInitialCenter();

    const map = new maplibregl.Map({
      container: mapDiv,
      style: DARK_RASTER_STYLE,
      center: initialCenter,
      zoom: DEFAULT_ZOOM,
      attributionControl: false,
    });

    const overlay = new MapboxOverlay({
      interleaved: false,
      layers: this.buildLayers(),
    });

    map.addControl(overlay);

    this.map = map;
    this.overlay = overlay;
    this.mounted = true;
  }

  public onGraphDelta(delta: GraphDeltaEvent): void {
    if (!this.mounted) {
      return;
    }

    switch (delta.kind) {
      case 'state_delta': {
        const existing = this.nodes.get(delta.node_id);
        this.nodes.set(delta.node_id, {
          node_id: delta.node_id,
          state: delta.current_state,
          position: delta.position ?? existing?.position ?? null,
          labels: existing?.labels ?? {},
          last_summary_stats:
            Object.keys(delta.summary_stats).length > 0
              ? delta.summary_stats
              : (existing?.last_summary_stats ?? {}),
          in_cycle: existing?.in_cycle ?? false,
          impact_count: existing?.impact_count ?? 0,
        });
        this.refreshLayers();
        break;
      }
      case 'topology_updated': {
        this.nodes.clear();
        for (const node of delta.nodes) {
          this.nodes.set(node.node_id, node);
        }
        this.edges = [...delta.edges];
        this.refreshLayers();
        break;
      }
      case 'rca_report': {
        this.rootCauseIds.clear();
        for (const rc of delta.report.root_causes) {
          this.rootCauseIds.add(rc.node_id);
        }
        this.refreshLayers();
        break;
      }
      case 'resync_required': {
        // Resync snapshot will arrive via `topology_updated` right after stream resync.
        break;
      }
    }
  }

  public onHighlightNodes(nodeIds: string[]): void {
    if (!this.mounted) {
      return;
    }
    this.highlightedIds.clear();
    for (const id of nodeIds) {
      this.highlightedIds.add(id);
    }
    this.refreshLayers();
  }

  public unmount(): void {
    if (!this.mounted) {
      return;
    }
    this.mounted = false;

    if (this.map !== null && this.overlay !== null) {
      this.map.removeControl(this.overlay);
    }
    if (this.overlay !== null) {
      // Mandatory WebGL resource deallocation for Deck.gl.
      this.overlay.finalize();
      this.overlay = null;
    }
    if (this.map !== null) {
      // Mandatory WebGL context deallocation for MapLibre GL JS.
      this.map.remove();
      this.map = null;
    }
    if (this.container !== null) {
      this.container.replaceChildren();
      this.container = null;
    }

    this.callbacks = null;
    this.nodes.clear();
    this.edges = [];
    this.highlightedIds.clear();
    this.rootCauseIds.clear();
  }

  private applySnapshot(snapshot: GraphSnapshot): void {
    this.nodes.clear();
    for (const node of snapshot.nodes) {
      this.nodes.set(node.node_id, node);
    }
    this.edges = [...snapshot.edges];
    this.rootCauseIds.clear();
    for (const rc of snapshot.rca.root_causes) {
      this.rootCauseIds.add(rc.node_id);
    }
  }

  private computeInitialCenter(): [number, number] {
    for (const node of this.nodes.values()) {
      if (node.position !== null && node.position.kind === 'geo') {
        return [node.position.longitude, node.position.latitude];
      }
    }
    return DEFAULT_CENTER;
  }

  private buildGeoData(): { geoNodes: GeoNodeDatum[]; geoEdges: GeoEdgeDatum[] } {
    const geoCoords = new Map<string, [number, number]>();
    const geoNodes: GeoNodeDatum[] = [];

    for (const node of this.nodes.values()) {
      if (node.position !== null && node.position.kind === 'geo') {
        const coords: [number, number] = [node.position.longitude, node.position.latitude];
        geoCoords.set(node.node_id, coords);
        geoNodes.push({
          node_id: node.node_id,
          state: node.state,
          position: coords,
          isHighlighted: this.highlightedIds.has(node.node_id),
          isRootCause: this.rootCauseIds.has(node.node_id),
          inCycle: node.in_cycle,
        });
      }
    }

    const geoEdges: GeoEdgeDatum[] = [];
    for (const edge of this.edges) {
      const sourcePosition = geoCoords.get(edge.from);
      const targetPosition = geoCoords.get(edge.to);
      if (sourcePosition !== undefined && targetPosition !== undefined) {
        geoEdges.push({
          from: edge.from,
          to: edge.to,
          sourcePosition,
          targetPosition,
          edgeType: edge.edge_type,
        });
      }
    }

    return { geoNodes, geoEdges };
  }

  private buildLayers(): [
    LineLayer<GeoEdgeDatum>,
    ScatterplotLayer<GeoNodeDatum>,
    ScatterplotLayer<GeoNodeDatum>,
  ] {
    const { geoNodes, geoEdges } = this.buildGeoData();
    const haloNodes = geoNodes.filter((n) => n.isHighlighted || n.isRootCause);

    const edgeLayer = new LineLayer<GeoEdgeDatum>({
      id: 'medusa-geo-edges',
      data: geoEdges,
      getSourcePosition: (d) => d.sourcePosition,
      getTargetPosition: (d) => d.targetPosition,
      getColor: (d) => edgeTypeColor(d.edgeType),
      getWidth: (d) => (d.edgeType.type === 'hard_depends' ? 3 : 2),
      widthUnits: 'pixels',
      pickable: false,
    });

    const haloLayer = new ScatterplotLayer<GeoNodeDatum>({
      id: 'medusa-geo-halos',
      data: haloNodes,
      getPosition: (d) => d.position,
      getRadius: 22,
      radiusUnits: 'pixels',
      stroked: true,
      filled: true,
      lineWidthMinPixels: 2,
      getFillColor: (d): RgbaColor =>
        d.isRootCause ? [239, 68, 68, 55] : [56, 189, 248, 55],
      getLineColor: (d): RgbaColor =>
        d.isRootCause ? [248, 113, 113, 220] : [56, 189, 248, 220],
      pickable: false,
    });

    const nodeLayer = new ScatterplotLayer<GeoNodeDatum>({
      id: 'medusa-geo-nodes',
      data: geoNodes,
      getPosition: (d) => d.position,
      getRadius: (d) => (d.isRootCause || d.isHighlighted ? 11 : 8),
      radiusUnits: 'pixels',
      stroked: true,
      filled: true,
      lineWidthMinPixels: 1.5,
      getFillColor: (d) => nodeStateColor(d.state),
      getLineColor: [244, 244, 245, 220],
      pickable: true,
      onClick: (info: PickingInfo<GeoNodeDatum>) => {
        if (info.object !== undefined && this.callbacks !== null) {
          this.callbacks.onNodeSelect(info.object.node_id);
        }
      },
    });

    return [edgeLayer, haloLayer, nodeLayer];
  }

  private refreshLayers(): void {
    if (this.overlay !== null) {
      this.overlay.setProps({ layers: this.buildLayers() });
    }
  }
}

export function createPlugin(): VisualizationPlugin {
  return new GeoMap2dPlugin();
}

export default createPlugin;
