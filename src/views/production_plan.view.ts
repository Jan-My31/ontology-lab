import * as UI from '@objectstack/spec/ui';

/**
 * Production Plan Views
 */
const productionPlanViews: UI.View = {
  // A views container is registered under the object it binds to: `object`
  // is its identity, so it declares no `name` or `label` of its own. The
  // label people see is the list view's, below.
  object: 'order_lab_production_plan',
  list: {
    label: 'All Production Plans',
    type: 'grid',
    columns: [
      { field: 'name' },
      { field: 'order' },
      { field: 'production_line' },
      { field: 'planned_finish' },
      { field: 'quantity' },
      { field: 'status' },
    ],
    sort: [{ field: 'name', order: 'asc' }],
    pagination: { pageSize: 25 },
  },
};

export default productionPlanViews;
